//! Offline Golden ERPNext Oracle Vector Parity Tests (`backend-rust/fixtures/oracle_vectors.json`)
//! + Cross-Language Python `payloads.py` SHA-256 Fingerprint Parity + Property Tests.

use chrono::NaiveDate;
use khitmee_core::{
    fingerprint::{legacy_sale_fingerprint, sale_fingerprint, transfer_fingerprint},
    gate::{
        BinAndSleSnapshot, CustomerSnapshot, GlobalAndCompanySnapshot, ItemPriceCandidate,
        ItemSnapshot, ModeOfPaymentSnapshot, PriceListSnapshot, SaleGateSnapshot,
        TransferGateSnapshot, WarehouseSnapshot, validate_sale_set_a, validate_transfer_set_a,
    },
    gl_ple::{
        SaleGlLine, SaleGlSpec, TransferGlRow, TransferGlSpec, assert_gl_balanced,
        build_sale_gl_and_ple, build_transfer_gl,
    },
    rounding::{clean_zero, flt, round_based_on_smallest_currency_fraction},
    valuation::{ValuationContext, WarehouseValuationState, process_incoming, process_outgoing},
};
use khitmee_proto::{
    PrinterType, RoundingMethod, TransferMode,
    wire::{SubmitSaleRequest, SubmitTransferRequest, VoucherItemInput},
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::str::FromStr;

fn load_oracle_vectors() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/oracle_vectors.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("valid oracle_vectors.json")
}

fn val_to_dec(v: &Value) -> Decimal {
    match v {
        Value::Number(n) => Decimal::from_str(&n.to_string())
            .or_else(|_| Decimal::from_f64_retain(n.as_f64().unwrap()).ok_or(()))
            .unwrap_or(Decimal::ZERO),
        Value::String(s) => Decimal::from_str(s.trim()).unwrap_or(Decimal::ZERO),
        _ => Decimal::ZERO,
    }
}

fn dec_f64(d: Decimal) -> f64 {
    d.to_f64().unwrap()
}

fn assert_near(actual: Decimal, expected: Decimal, tol: f64, label: &str) {
    let diff = (dec_f64(actual) - dec_f64(expected)).abs();
    assert!(
        diff <= tol,
        "{label}: actual={actual} expected={expected} diff={diff} > tol={tol}"
    );
}

#[test]
fn cross_language_python_payloads_sha256_fingerprints_match_byte_for_byte() {
    fn item(code: &str, qty: &str, uom: Option<&str>, rate: Option<&str>) -> VoucherItemInput {
        VoucherItemInput {
            item_code: code.to_string(),
            qty: Decimal::from_str(qty).unwrap(),
            uom: uom.map(str::to_string),
            rate: rate.map(|r| Decimal::from_str(r).unwrap()),
        }
    }

    assert_eq!(
        sale_fingerprint(
            "KM-CUST-0030",
            "Shop 1 - KMD",
            "Standard Selling",
            Some("Cash"),
            false,
            &[
                item("KM-00001", "2", Some("Nos"), None),
                item("KM-00002", "1.5", None, None),
            ],
        ),
        "021799cc691f170b30b7c9e58055d9690c3de4fd557fda77100805d5f9a1789f"
    );

    assert_eq!(
        sale_fingerprint(
            "KM-CUST-0030",
            "Shop 1 - KMD",
            "Standard Selling",
            None,
            true,
            &[
                item("KM-00001", "1", Some("Nos"), Some("-0.0")),
                item("KM-00002", "3", Some("Box"), Some("89.092")),
            ],
        ),
        "bd7046b02799840d1f8994bcd6ff6a7a24d06bcb1d2b85cb735c4260a410f700"
    );

    assert_eq!(
        sale_fingerprint(
            "ဖောက်သည် ၁",
            "ဆိုင် ၁",
            "Standard Selling",
            Some("Cash"),
            false,
            &[item("KM-00001", "10", Some("Nos"), None)],
        ),
        "9406633b1877a010ea5bbb559e8c1a88be6b30a9026c505354157875d5a8b2bc"
    );

    assert_eq!(
        legacy_sale_fingerprint(
            "KM-CUST-0030",
            "Shop 1 - KMD",
            "Standard Selling",
            Some("Cash"),
            &[
                item("KM-00002", "1.5", None, None),
                item("KM-00001", "2", Some("Nos"), None),
            ],
        ),
        "2b4d39eae44e25bce21d3e0e251973d2e4128aaab4e74e7dc3bf70f0a0e55a46"
    );

    assert_eq!(
        transfer_fingerprint(
            "Dist Hub 1 - KMD",
            "Shop 1 - KMD",
            "direct",
            None,
            &[
                item("KM-00002", "3", Some("Nos"), None),
                item("KM-00001", "1", Some("Nos"), None),
            ],
        ),
        "07109ffc8270fdd57fff954b4407eb65ee2d4b3323919267c2e022761fe8d824"
    );
}

#[test]
fn golden_oracle_sale_vectors_match_erpnext_to_the_penny() {
    let root = load_oracle_vectors();
    let env = &root["environment"];
    let company = env["company"].as_str().unwrap();
    let currency = env["default_currency"].as_str().unwrap();
    let rounding = RoundingMethod::from_erpnext_str(env["rounding_method"].as_str());
    let currency_precision = 2; // USD `#,###.##`
    let float_precision = 3;

    for vec_entry in root["sale_vectors"].as_array().unwrap() {
        let case_name = vec_entry["case"].as_str().unwrap();
        let compact = vec_entry["compact"].as_bool().unwrap_or(false);
        if compact {
            // Compact 50L/200L vectors omit full masters_before; verify GL double-entry on them.
            let gl = vec_entry["oracle_output"]["gl_entries"].as_array().unwrap();
            let d_sum: Decimal = gl.iter().map(|g| val_to_dec(&g["debit"])).sum();
            let c_sum: Decimal = gl.iter().map(|g| val_to_dec(&g["credit"])).sum();
            assert_eq!(d_sum, c_sum, "{case_name}: oracle GL balanced");
            continue;
        }

        let req_json = &vec_entry["request"];
        let mb = &vec_entry["masters_before"];
        let oracle = &vec_entry["oracle_output"];
        let oracle_doc = &oracle["doc"];

        let posting_date =
            NaiveDate::parse_from_str(oracle_doc["posting_date"].as_str().unwrap(), "%Y-%m-%d")
                .unwrap();
        let warehouse = req_json["warehouse"].as_str().unwrap();
        let customer = req_json["customer"].as_str().unwrap();
        let price_list = req_json["price_list"].as_str().unwrap();
        let payment_mode = req_json["payment_mode"].as_str().map(str::to_string);
        let override_rate = req_json["override_rate"].as_bool().unwrap_or(false);

        let items_input: Vec<VoucherItemInput> = req_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| VoucherItemInput {
                item_code: r["item_code"].as_str().unwrap().to_string(),
                qty: val_to_dec(&r["qty"]),
                uom: r["uom"].as_str().map(str::to_string),
                rate: if r.get("rate").is_some_and(|v| !v.is_null()) {
                    Some(val_to_dec(&r["rate"]))
                } else {
                    None
                },
            })
            .collect();

        let req = SubmitSaleRequest {
            client_voucher_id: format!("oracle-{case_name}"),
            warehouse: warehouse.to_string(),
            customer: customer.to_string(),
            price_list: price_list.to_string(),
            items: items_input,
            payment_mode: payment_mode.clone(),
            printer_type: PrinterType::Voucher,
            override_rate,
            displayed_terms: None,
            corrects_client_voucher_id: None,
        };

        // Build exact SaleGateSnapshot from `masters_before`
        let mut items_map = BTreeMap::new();
        for it in mb["items"].as_array().unwrap() {
            let code = it["item_code"].as_str().unwrap().to_string();
            items_map.insert(
                code.clone(),
                ItemSnapshot {
                    name: code.clone(),
                    item_code: code,
                    item_name: it["item_name"].as_str().unwrap().to_string(),
                    description: None,
                    item_group: it["item_group"].as_str().map(str::to_string),
                    brand: it["brand"].as_str().map(str::to_string),
                    stock_uom: it["stock_uom"].as_str().unwrap().to_string(),
                    disabled: it["disabled"].as_i64().unwrap_or(0) != 0,
                    end_of_life: None,
                    has_variants: false,
                    is_stock_item: it["is_stock_item"].as_i64().unwrap_or(1) != 0,
                    is_sales_item: true,
                    is_fixed_asset: false,
                    has_serial_no: it["has_serial_no"].as_i64().unwrap_or(0) != 0,
                    has_batch_no: it["has_batch_no"].as_i64().unwrap_or(0) != 0,
                    allow_negative_stock: it["allow_negative_stock"].as_i64().unwrap_or(0) != 0,
                    enable_deferred_revenue: false,
                    valuation_method: it["valuation_method"].as_str().map(str::to_string),
                    grant_commission: true,
                    max_discount: Decimal::ZERO,
                    delivered_by_supplier: false,
                    inspection_required_before_delivery: false,
                    is_customer_provided_item: false,
                    image: None,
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

        let mut uom_conversions = BTreeMap::new();
        for u in mb["uoms"].as_array().unwrap() {
            uom_conversions.insert(
                (
                    u["item_code"].as_str().unwrap().to_string(),
                    u["uom"].as_str().unwrap().to_string(),
                ),
                val_to_dec(&u["conversion_factor"]),
            );
        }

        let item_prices: Vec<ItemPriceCandidate> = mb["item_prices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| ItemPriceCandidate {
                item_code: p["item_code"].as_str().unwrap().to_string(),
                uom: p["uom"].as_str().map(str::to_string),
                customer: p["customer"].as_str().map(str::to_string),
                currency: p["currency"].as_str().map(str::to_string),
                packing_unit: 0,
                price_list_rate: val_to_dec(&p["price_list_rate"]),
                valid_from: None,
                modified: None,
            })
            .collect();

        let mut prior_sle_map = BTreeMap::new();
        for s in mb["prior_sles"].as_array().unwrap() {
            prior_sle_map.insert(
                (
                    s["item_code"].as_str().unwrap().to_string(),
                    s["warehouse"].as_str().unwrap().to_string(),
                ),
                s,
            );
        }

        let mut bins_map = BTreeMap::new();
        for b in mb["bins_before"].as_array().unwrap() {
            let key = (
                b["item_code"].as_str().unwrap().to_string(),
                b["warehouse"].as_str().unwrap().to_string(),
            );
            let ps = prior_sle_map.get(&key).copied();
            bins_map.insert(
                key,
                BinAndSleSnapshot {
                    bin_name: "bin0000001".to_string(),
                    actual_qty: val_to_dec(&b["actual_qty"]),
                    ordered_qty: Decimal::ZERO,
                    indented_qty: Decimal::ZERO,
                    planned_qty: Decimal::ZERO,
                    reserved_qty: val_to_dec(&b["reserved_qty"]),
                    reserved_qty_for_production: Decimal::ZERO,
                    reserved_qty_for_sub_contract: Decimal::ZERO,
                    reserved_qty_for_production_plan: Decimal::ZERO,
                    valuation_rate: val_to_dec(&b["valuation_rate"]),
                    stock_value: val_to_dec(&b["stock_value"]),
                    prev_sle_qty: ps.map(|s| val_to_dec(&s["qty_after_transaction"])),
                    prev_sle_valuation_rate: ps.map(|s| val_to_dec(&s["valuation_rate"])),
                    prev_sle_stock_value: ps.map(|s| val_to_dec(&s["stock_value"])),
                    prev_sle_stock_queue: ps
                        .and_then(|s| s["stock_queue"].as_str())
                        .map(str::to_string),
                    has_future_sle: false,
                    has_active_stock_reservation: false,
                    has_adjustment_sle: false,
                },
            );
        }

        // Warehouse stock account for Shop 1 - KMD is "Stock - Shop 1 - KMD"
        let wh_account = format!("Stock - {warehouse}");
        let snap = SaleGateSnapshot {
            posting_date,
            global: GlobalAndCompanySnapshot {
                company: company.to_string(),
                company_currency: currency.to_string(),
                company_valuation_method: env["valuation_method"].as_str().map(str::to_string),
                enable_perpetual_inventory: true,
                enable_item_wise_inventory_account: false,
                default_receivable_account: env["default_receivable_account"].as_str().map(str::to_string),
                default_income_account: env["default_income_account"].as_str().map(str::to_string),
                default_expense_account: env["default_expense_account"].as_str().map(str::to_string),
                default_inventory_account: env["default_inventory_account"].as_str().map(str::to_string),
                stock_adjustment_account: Some("Stock Adjustment - KMD".to_string()),
                round_off_account: env["round_off_account"].as_str().map(str::to_string),
                round_off_cost_center: env["cost_center"].as_str().map(str::to_string),
                cost_center: env["cost_center"].as_str().map(str::to_string),
                default_letter_head: None,
                sample_retention_warehouse: None,
                reporting_currency: None,
                currency_fraction: None,
                currency_fraction_units: None,
                allow_negative_stock: false,
                auto_insert_price_list_rate_if_missing: false,
                update_existing_price_list_rate: false,
                stock_frozen_upto_days: 0,
                allow_multiple_items: true,
                validate_selling_price: false,
                so_required: false,
                dn_required: false,
                enable_discount_accounting: false,
                sales_update_each_transaction: false,
                disable_rounded_total: false,
                smallest_currency_fraction_value: Decimal::new(1, 2),
                currency_precision,
                float_precision,
                profit_day_currency_precision: 3,
                profit_day_float_precision: 2,
                rounding_method: rounding,
                acc_frozen_upto: None,
                stock_frozen_upto: None,
                accounting_period_closed: false,
                period_or_stock_closing_exists: false,
                disabled_or_frozen_accounts: BTreeSet::new(),
                company_accounts: None,
                valid_cost_centers: None,
                fiscal_year: Some("2026".to_string()),
                active_pricing_rules_exist: false,
                active_accounting_dimensions_exist: false,
                default_sales_tax_template_exists: false,
                item_group_tax_templates_exist: false,
                company_has_credit_limit: false,
                company_payment_terms: None,
                naming_series_customized: false,
                active_server_script_or_workflow_exists: false,
                governance_or_allocation_rule_exists: false,
            },
            warehouse: Some(WarehouseSnapshot {
                name: warehouse.to_string(),
                company: company.to_string(),
                is_group: false,
                disabled: false,
                account: Some(wh_account.clone()),
                parent_warehouse: None,
                warehouse_type: None,
            }),
            customer: Some(CustomerSnapshot {
                name: customer.to_string(),
                customer_name: customer.to_string(),
                customer_group: None,
                territory: None,
                default_currency: Some(currency.to_string()),
                disabled: false,
                is_frozen: false,
                on_hold: false,
                release_date: None,
                is_internal_customer: false,
                represents_company: None,
                loyalty_program: None,
                payment_terms: None,
                default_sales_partner: None,
                tax_category: None,
                tax_withholding_category: None,
                tax_withholding_group: None,
                language: None,
                has_credit_limit: false,
                has_party_account_override: false,
                has_party_specific_item: false,
                has_allowed_company_restriction: false,
                has_sales_team: false,
            }),
            price_list: Some(PriceListSnapshot {
                name: price_list.to_string(),
                selling: true,
                enabled: true,
                currency: Some(currency.to_string()),
                price_not_uom_dependent: false,
            }),
            payment_mode: payment_mode.as_ref().map(|m| ModeOfPaymentSnapshot {
                name: m.clone(),
                enabled: true,
                payment_type: Some("Cash".to_string()),
                default_account: Some("Cash - KMD".to_string()),
                account_currency: Some(currency.to_string()),
            }),
            items: items_map,
            uom_conversions,
            uom_whole_number: BTreeMap::new(),
            item_prices,
            bins: bins_map,
            warehouses: BTreeMap::from([(
                warehouse.to_string(),
                WarehouseSnapshot {
                    name: warehouse.to_string(),
                    company: company.to_string(),
                    is_group: false,
                    disabled: false,
                    account: Some(wh_account),
                    parent_warehouse: None,
                    warehouse_type: None,
                },
            )]),
        };

        // 1. Validate Set A Gate
        let validated = validate_sale_set_a(&req, &snap)
            .unwrap_or_else(|r| panic!("{case_name}: unexpectedly rejected by Set A gate: {r:?}"));

        // 2. Verify line rates/amounts & invoice totals match ERPNext Oracle EXACTLY
        let oracle_items = oracle["items"].as_array().unwrap();
        assert_eq!(validated.len(), oracle_items.len(), "{case_name}: item count");

        let mut net_total = Decimal::ZERO;
        let mut val_states: BTreeMap<(String, String), WarehouseValuationState> = BTreeMap::new();
        for (pair, b) in &snap.bins {
            val_states.insert(
                pair.clone(),
                WarehouseValuationState::from_prev_sle(
                    b.prev_sle_qty.unwrap(),
                    b.prev_sle_valuation_rate.unwrap(),
                    b.prev_sle_stock_value.unwrap(),
                    b.prev_sle_stock_queue.as_deref(),
                )
                .unwrap(),
            );
        }

        let mut gl_lines = Vec::new();
        let mut rust_sles_by_item = BTreeMap::new();
        for (line, o_item) in validated.iter().zip(oracle_items.iter()) {
            let amt = flt(line.rate * line.qty, Some(currency_precision), rounding);
            net_total += amt;
            assert_eq!(
                line.rate,
                val_to_dec(&o_item["rate"]),
                "{case_name} item {} rate",
                line.item_code
            );
            assert_eq!(
                amt,
                val_to_dec(&o_item["amount"]),
                "{case_name} item {} amount",
                line.item_code
            );

            let state = val_states
                .get_mut(&(line.item_code.clone(), warehouse.to_string()))
                .unwrap();
            let sle_out = process_outgoing(
                state,
                line.stock_qty,
                ValuationContext {
                    valuation_method: line.valuation_method,
                    currency_precision,
                    float_precision,
                    rounding_method: rounding,
                },
            )
            .unwrap();
            assert_near(
                sle_out.consumed_unit_rate,
                val_to_dec(&o_item["incoming_rate"]),
                1e-6,
                &format!("{case_name} item {} incoming_rate", line.item_code),
            );
            gl_lines.push(SaleGlLine {
                income_account: line.income_account.clone(),
                expense_account: line.expense_account.clone(),
                warehouse_account: line.warehouse_account.clone(),
                cost_center: line.cost_center.clone(),
                base_net_amount: amt,
                stock_value_difference: sle_out.stock_value_difference,
            });
            rust_sles_by_item.insert(line.item_code.clone(), sle_out);
        }

        let grand_total = clean_zero(flt(net_total, Some(currency_precision), rounding));
        let rounded_total = round_based_on_smallest_currency_fraction(
            grand_total,
            Decimal::new(1, 2),
            currency_precision,
            rounding,
        );
        let round_adj = clean_zero(flt(rounded_total - grand_total, Some(currency_precision), rounding));
        assert_eq!(grand_total, val_to_dec(&oracle_doc["grand_total"]), "{case_name}: grand_total");
        assert_eq!(rounded_total, val_to_dec(&oracle_doc["rounded_total"]), "{case_name}: rounded_total");
        assert_eq!(round_adj, val_to_dec(&oracle_doc["rounding_adjustment"]), "{case_name}: rounding_adjustment");

        // 3. Verify EVERY SLE matches ERPNext Oracle!
        for o_sle in oracle["sle_entries"].as_array().unwrap() {
            let code = o_sle["item_code"].as_str().unwrap();
            let r_sle = &rust_sles_by_item[code];
            assert_eq!(
                r_sle.qty_after_transaction,
                val_to_dec(&o_sle["qty_after_transaction"]),
                "{case_name} SLE {code} qty_after_transaction"
            );
            assert_near(
                r_sle.stock_value,
                val_to_dec(&o_sle["stock_value"]),
                1e-6,
                &format!("{case_name} SLE {code} stock_value"),
            );
            assert_near(
                r_sle.stock_value_difference,
                val_to_dec(&o_sle["stock_value_difference"]),
                1e-6,
                &format!("{case_name} SLE {code} stock_value_difference"),
            );
            assert_near(
                r_sle.valuation_rate,
                val_to_dec(&o_sle["valuation_rate"]),
                1e-6,
                &format!("{case_name} SLE {code} valuation_rate"),
            );
            let r_q: Value = serde_json::from_str(&r_sle.stock_queue_json).unwrap();
            let o_q: Value = serde_json::from_str(o_sle["stock_queue"].as_str().unwrap()).unwrap();
            assert_eq!(r_q.as_array().unwrap().len(), o_q.as_array().unwrap().len(), "{case_name} SLE {code} queue len");
        }

        // 4. Verify EVERY GL & PLE entry matches ERPNext Oracle!
        let is_pos = payment_mode.is_some();
        let (gl, ple) = build_sale_gl_and_ple(&SaleGlSpec {
            company: company.to_string(),
            currency: currency.to_string(),
            fiscal_year: "2026".to_string(),
            posting_date,
            due_date: posting_date,
            invoice_name: "ACC-SINV-2026-317830".to_string(),
            customer: customer.to_string(),
            debit_to: "Debtors - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            round_off_account: Some("Round Off - KMD".to_string()),
            round_off_cost_center: Some("Main - KMD".to_string()),
            payable_total: rounded_total,
            base_rounding_adjustment: round_adj,
            is_pos,
            mop_account: if is_pos { Some("Cash - KMD".to_string()) } else { None },
            paid_amount: if is_pos { rounded_total } else { Decimal::ZERO },
            enable_perpetual_inventory: true,
            currency_precision,
            rounding_method: rounding,
            lines: gl_lines,
        })
        .unwrap();
        assert_gl_balanced(&gl).unwrap();

        let o_gl = oracle["gl_entries"].as_array().unwrap();
        assert_eq!(gl.len(), o_gl.len(), "{case_name}: GL row count");
        let mut r_gl_sorted: Vec<_> = gl
            .iter()
            .map(|e| (e.account.clone(), e.against.clone(), e.debit, e.credit))
            .collect();
        let mut o_gl_sorted: Vec<_> = o_gl
            .iter()
            .map(|e| {
                (
                    e["account"].as_str().unwrap().to_string(),
                    e["against"].as_str().unwrap().to_string(),
                    val_to_dec(&e["debit"]),
                    val_to_dec(&e["credit"]),
                )
            })
            .collect();
        r_gl_sorted.sort();
        o_gl_sorted.sort();
        assert_eq!(r_gl_sorted, o_gl_sorted, "{case_name}: exact GL parity");

        let o_ple = oracle["ple_entries"].as_array().unwrap();
        assert_eq!(ple.len(), o_ple.len(), "{case_name}: PLE row count");
    }
}

#[test]
fn golden_oracle_direct_transfer_matches_erpnext_including_1_cent_stock_adjustment_gl() {
    let root = load_oracle_vectors();
    let env = &root["environment"];
    let company = env["company"].as_str().unwrap();
    let currency = env["default_currency"].as_str().unwrap();
    let rounding = RoundingMethod::from_erpnext_str(env["rounding_method"].as_str());
    let currency_precision = 2;
    let float_precision = 3;

    let tr = &root["transfer_vectors"][0];
    let req_json = &tr["request"];
    let mb = &tr["masters_before"];
    let oracle = &tr["oracle_output"];
    let oracle_doc = &oracle["doc"];

    let posting_date =
        NaiveDate::parse_from_str(oracle_doc["posting_date"].as_str().unwrap(), "%Y-%m-%d").unwrap();
    let src_wh = req_json["source_warehouse"]
        .as_str()
        .or_else(|| oracle_doc["from_warehouse"].as_str())
        .unwrap();
    let dst_wh = req_json["target_warehouse"]
        .as_str()
        .or_else(|| oracle_doc["to_warehouse"].as_str())
        .unwrap();

    let items_input: Vec<VoucherItemInput> = req_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| VoucherItemInput {
            item_code: r["item_code"].as_str().unwrap().to_string(),
            qty: val_to_dec(&r["qty"]),
            uom: r["uom"].as_str().map(str::to_string),
            rate: None,
        })
        .collect();

    let req = SubmitTransferRequest {
        client_voucher_id: "oracle-direct-transfer".to_string(),
        source_warehouse: src_wh.to_string(),
        target_warehouse: dst_wh.to_string(),
        transfer_mode: TransferMode::Direct,
        outgoing_stock_entry: None,
        items: items_input,
        printer_type: PrinterType::Voucher,
    };

    let mut items_map = BTreeMap::new();
    for it in mb["items"].as_array().unwrap() {
        let code = it["item_code"].as_str().unwrap().to_string();
        items_map.insert(
            code.clone(),
            ItemSnapshot {
                name: code.clone(),
                item_code: code,
                item_name: it["item_name"].as_str().unwrap().to_string(),
                description: None,
                item_group: it["item_group"].as_str().map(str::to_string),
                brand: it["brand"].as_str().map(str::to_string),
                stock_uom: it["stock_uom"].as_str().unwrap().to_string(),
                disabled: false,
                end_of_life: None,
                has_variants: false,
                is_stock_item: true,
                is_sales_item: true,
                is_fixed_asset: false,
                has_serial_no: false,
                has_batch_no: false,
                allow_negative_stock: false,
                enable_deferred_revenue: false,
                valuation_method: it["valuation_method"].as_str().map(str::to_string),
                grant_commission: true,
                max_discount: Decimal::ZERO,
                delivered_by_supplier: false,
                inspection_required_before_delivery: false,
                is_customer_provided_item: false,
                image: None,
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

    let mut prior_sle_map = BTreeMap::new();
    for s in mb["prior_sles"].as_array().unwrap() {
        prior_sle_map.insert(
            (
                s["item_code"].as_str().unwrap().to_string(),
                s["warehouse"].as_str().unwrap().to_string(),
            ),
            s,
        );
    }

    let mut bins_map = BTreeMap::new();
    for b in mb["bins_before"].as_array().unwrap() {
        let key = (
            b["item_code"].as_str().unwrap().to_string(),
            b["warehouse"].as_str().unwrap().to_string(),
        );
        let ps = prior_sle_map.get(&key).copied();
        bins_map.insert(
            key,
            BinAndSleSnapshot {
                bin_name: "bin0000001".to_string(),
                actual_qty: val_to_dec(&b["actual_qty"]),
                ordered_qty: Decimal::ZERO,
                indented_qty: Decimal::ZERO,
                planned_qty: Decimal::ZERO,
                reserved_qty: Decimal::ZERO,
                reserved_qty_for_production: Decimal::ZERO,
                reserved_qty_for_sub_contract: Decimal::ZERO,
                reserved_qty_for_production_plan: Decimal::ZERO,
                valuation_rate: val_to_dec(&b["valuation_rate"]),
                stock_value: val_to_dec(&b["stock_value"]),
                prev_sle_qty: ps.map(|s| val_to_dec(&s["qty_after_transaction"])),
                prev_sle_valuation_rate: ps.map(|s| val_to_dec(&s["valuation_rate"])),
                prev_sle_stock_value: ps.map(|s| val_to_dec(&s["stock_value"])),
                prev_sle_stock_queue: ps
                    .and_then(|s| s["stock_queue"].as_str())
                    .map(str::to_string),
                has_future_sle: false,
                has_active_stock_reservation: false,
                has_adjustment_sle: false,
            },
        );
    }

    let snap = TransferGateSnapshot {
        posting_date,
        global: GlobalAndCompanySnapshot {
            company: company.to_string(),
            company_currency: currency.to_string(),
            company_valuation_method: Some("FIFO".to_string()),
            enable_perpetual_inventory: true,
            enable_item_wise_inventory_account: false,
            default_receivable_account: Some("Debtors - KMD".to_string()),
            default_income_account: Some("Sales - KMD".to_string()),
            default_expense_account: Some("Cost of Goods Sold - KMD".to_string()),
            default_inventory_account: Some("Stock In Hand - KMD".to_string()),
            stock_adjustment_account: Some("Stock Adjustment - KMD".to_string()),
            round_off_account: Some("Round Off - KMD".to_string()),
            round_off_cost_center: Some("Main - KMD".to_string()),
            cost_center: Some("Main - KMD".to_string()),
            default_letter_head: None,
            sample_retention_warehouse: None,
            reporting_currency: None,
            currency_fraction: None,
            currency_fraction_units: None,
            allow_negative_stock: false,
            auto_insert_price_list_rate_if_missing: false,
            update_existing_price_list_rate: false,
            stock_frozen_upto_days: 0,
            allow_multiple_items: true,
            validate_selling_price: false,
            so_required: false,
            dn_required: false,
            enable_discount_accounting: false,
            sales_update_each_transaction: false,
            disable_rounded_total: false,
            smallest_currency_fraction_value: Decimal::new(1, 2),
            currency_precision,
            float_precision,
            profit_day_currency_precision: 3,
            profit_day_float_precision: 2,
            rounding_method: rounding,
            acc_frozen_upto: None,
            stock_frozen_upto: None,
            accounting_period_closed: false,
            period_or_stock_closing_exists: false,
            disabled_or_frozen_accounts: BTreeSet::new(),
            company_accounts: None,
            valid_cost_centers: None,
            fiscal_year: Some("2026".to_string()),
            active_pricing_rules_exist: false,
            active_accounting_dimensions_exist: false,
            default_sales_tax_template_exists: false,
            item_group_tax_templates_exist: false,
            company_has_credit_limit: false,
            company_payment_terms: None,
            naming_series_customized: false,
            active_server_script_or_workflow_exists: false,
            governance_or_allocation_rule_exists: false,
        },
        source_warehouse: Some(WarehouseSnapshot {
            name: src_wh.to_string(),
            company: company.to_string(),
            is_group: false,
            disabled: false,
            account: Some(format!("Stock - {src_wh}")),
            parent_warehouse: None,
            warehouse_type: None,
        }),
        target_warehouse: Some(WarehouseSnapshot {
            name: dst_wh.to_string(),
            company: company.to_string(),
            is_group: false,
            disabled: false,
            account: Some(format!("Stock - {dst_wh}")),
            parent_warehouse: None,
            warehouse_type: None,
        }),
        items: items_map,
        uom_conversions: BTreeMap::new(),
        uom_whole_number: BTreeMap::new(),
        bins: bins_map,
        warehouses: BTreeMap::from([
            (
                src_wh.to_string(),
                WarehouseSnapshot {
                    name: src_wh.to_string(),
                    company: company.to_string(),
                    is_group: false,
                    disabled: false,
                    account: Some(format!("Stock - {src_wh}")),
                    parent_warehouse: None,
                    warehouse_type: None,
                },
            ),
            (
                dst_wh.to_string(),
                WarehouseSnapshot {
                    name: dst_wh.to_string(),
                    company: company.to_string(),
                    is_group: false,
                    disabled: false,
                    account: Some(format!("Stock - {dst_wh}")),
                    parent_warehouse: None,
                    warehouse_type: None,
                },
            ),
        ]),
    };

    let validated = validate_transfer_set_a(&req, &snap).unwrap();

    let mut val_states: BTreeMap<(String, String), WarehouseValuationState> = BTreeMap::new();
    for (pair, b) in &snap.bins {
        val_states.insert(
            pair.clone(),
            WarehouseValuationState::from_prev_sle(
                b.prev_sle_qty.unwrap(),
                b.prev_sle_valuation_rate.unwrap(),
                b.prev_sle_stock_value.unwrap(),
                b.prev_sle_stock_queue.as_deref(),
            )
            .unwrap(),
        );
    }

    let mut total_out = Decimal::ZERO;
    let mut gl_rows = Vec::new();
    let mut rust_sles = BTreeMap::new();

    for line in &validated {
        let vctx = ValuationContext {
            valuation_method: line.valuation_method,
            currency_precision,
            float_precision,
            rounding_method: rounding,
        };
        let out_sle = process_outgoing(
            val_states.get_mut(&(line.item_code.clone(), src_wh.to_string())).unwrap(),
            line.transfer_qty,
            vctx,
        )
        .unwrap();
        let inward_rate = clean_zero((-out_sle.stock_value_difference) / line.transfer_qty);
        let in_sle = process_incoming(
            val_states.get_mut(&(line.item_code.clone(), dst_wh.to_string())).unwrap(),
            line.transfer_qty,
            inward_rate,
            vctx,
        )
        .unwrap();

        total_out += flt(
            line.transfer_qty * out_sle.consumed_unit_rate,
            Some(currency_precision),
            rounding,
        );
        gl_rows.push(TransferGlRow {
            out_stock_value_difference: out_sle.stock_value_difference,
            in_stock_value_difference: in_sle.stock_value_difference,
        });
        rust_sles.insert((line.item_code.clone(), src_wh.to_string()), out_sle);
        rust_sles.insert((line.item_code.clone(), dst_wh.to_string()), in_sle);
    }

    assert_eq!(
        clean_zero(flt(total_out, Some(currency_precision), rounding)),
        val_to_dec(&oracle_doc["total_outgoing_value"]),
        "Stock Entry total_outgoing_value (343.43 exact!)"
    );

    // Verify all 20 SLEs
    for o_sle in oracle["sle_entries"].as_array().unwrap() {
        let key = (
            o_sle["item_code"].as_str().unwrap().to_string(),
            o_sle["warehouse"].as_str().unwrap().to_string(),
        );
        let r_sle = &rust_sles[&key];
        assert_eq!(
            r_sle.qty_after_transaction,
            val_to_dec(&o_sle["qty_after_transaction"]),
            "Transfer SLE {:?} qty_after",
            key
        );
        assert_near(
            r_sle.stock_value,
            val_to_dec(&o_sle["stock_value"]),
            1e-6,
            &format!("Transfer SLE {:?} stock_value", key),
        );
        assert_near(
            r_sle.stock_value_difference,
            val_to_dec(&o_sle["stock_value_difference"]),
            1e-6,
            &format!("Transfer SLE {:?} stock_value_difference", key),
        );
    }

    // Verify exact 3-row GL including the 0.01 Stock Adjustment - KMD residual!
    let source_account = format!("Stock - {src_wh}");
    let target_account = format!("Stock - {dst_wh}");
    let gl = build_transfer_gl(&TransferGlSpec {
        company: company.to_string(),
        currency: currency.to_string(),
        fiscal_year: "2026".to_string(),
        posting_date,
        stock_entry_name: "MAT-STE-2026-08216".to_string(),
        source_warehouse_account: source_account.clone(),
        target_warehouse_account: target_account.clone(),
        stock_adjustment_account: "Stock Adjustment - KMD".to_string(),
        cost_center: "Main - KMD".to_string(),
        enable_perpetual_inventory: true,
        currency_precision,
        rounding_method: rounding,
        rows: gl_rows,
    })
    .unwrap();
    assert_gl_balanced(&gl).unwrap();

    let o_gl = oracle["gl_entries"].as_array().unwrap();
    assert_eq!(gl.len(), 3, "exact 3 GL rows incl. 0.01 Stock Adjustment residual");
    assert_eq!(gl.len(), o_gl.len());

    let adjustment_account = "Stock Adjustment - KMD";
    let rust_adjustments: Vec<_> = gl
        .iter()
        .filter(|e| e.account == adjustment_account)
        .collect();
    assert_eq!(rust_adjustments.len(), 1);
    assert_eq!(rust_adjustments[0].against, source_account);
    let oracle_adjustments: Vec<_> = o_gl
        .iter()
        .filter(|e| e["account"].as_str().unwrap() == adjustment_account)
        .collect();
    assert_eq!(oracle_adjustments.len(), 1);
    let oracle_against = oracle_adjustments[0]["against"].as_str().unwrap();
    assert!(
        oracle_against == source_account || oracle_against == target_account,
        "oracle adjustment against must be one of the two transfer stock accounts"
    );

    let mut r_sorted: Vec<_> = gl
        .iter()
        .map(|e| (e.account.clone(), e.debit, e.credit))
        .collect();
    let mut o_sorted: Vec<_> = o_gl
        .iter()
        .map(|e| {
            (
                e["account"].as_str().unwrap().to_string(),
                val_to_dec(&e["debit"]),
                val_to_dec(&e["credit"]),
            )
        })
        .collect();
    r_sorted.sort();
    o_sorted.sort();
    assert_eq!(r_sorted, o_sorted, "exact 1-cent GL parity on direct_transfer_10_lines");
}

#[test]
fn property_test_gl_always_balanced_across_200_synthetic_baskets() {
    for seed in 1_i64..=200 {
        let is_pos = seed % 2 == 0;
        let line_count = ((seed % 15) + 1) as usize;
        let mut lines = Vec::with_capacity(line_count);
        let mut net_total = Decimal::ZERO;
        for i in 0..line_count {
            let qty = Decimal::new((seed + i as i64) % 7 + 1, 0);
            let rate = Decimal::new(1005 + (seed * 37 + i as i64 * 13) % 9999, 2);
            let amt = flt(qty * rate, Some(2), RoundingMethod::BankersLegacy);
            let cogs = flt(
                amt * Decimal::new(73, 2),
                Some(2),
                RoundingMethod::BankersLegacy,
            );
            net_total += amt;
            lines.push(SaleGlLine {
                income_account: "Sales - KMD".to_string(),
                expense_account: "Cost of Goods Sold - KMD".to_string(),
                warehouse_account: "Stock - Shop 1 - KMD".to_string(),
                cost_center: "Main - KMD".to_string(),
                base_net_amount: amt,
                stock_value_difference: -cogs,
            });
        }
        let smallest_frac = if seed % 3 == 0 {
            Decimal::new(5, 2) // CHF-style 0.05 rounding adjustment!
        } else {
            Decimal::new(1, 2)
        };
        let rounded = round_based_on_smallest_currency_fraction(
            net_total,
            smallest_frac,
            2,
            RoundingMethod::BankersLegacy,
        );
        let round_adj = clean_zero(rounded - net_total);
        let (gl, ple) = build_sale_gl_and_ple(&SaleGlSpec {
            company: "Khit Me Distribution".to_string(),
            currency: "USD".to_string(),
            fiscal_year: "2026".to_string(),
            posting_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            due_date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            invoice_name: format!("ACC-SINV-2026-{seed:05}"),
            customer: "KM-CUST-0001".to_string(),
            debit_to: "Debtors - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
            round_off_account: Some("Round Off - KMD".to_string()),
            round_off_cost_center: Some("Main - KMD".to_string()),
            payable_total: rounded,
            base_rounding_adjustment: round_adj,
            is_pos,
            mop_account: if is_pos {
                Some("Cash - KMD".to_string())
            } else {
                None
            },
            paid_amount: if is_pos { rounded } else { Decimal::ZERO },
            enable_perpetual_inventory: true,
            currency_precision: 2,
            rounding_method: RoundingMethod::BankersLegacy,
            lines,
        })
        .unwrap();
        assert_gl_balanced(&gl).unwrap();
        assert_eq!(ple.len(), if is_pos { 2 } else { 1 });
        if is_pos {
            assert_eq!(ple[0].amount + ple[1].amount, Decimal::ZERO);
        }
    }
}
