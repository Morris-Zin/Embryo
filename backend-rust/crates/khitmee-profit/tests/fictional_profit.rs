use chrono::NaiveDate;
use khitmee_profit::{
    invoice_detail::build_invoice_total_row,
    summary::{
        LinkedReturnEntry, ReplayContribution, StoredShopGroupRow, SummaryGroupBy,
        aggregate_stored_and_replay_rows, apply_linked_return_fold, format_summary_groups,
    },
};
use khitmee_proto::RoundingMethod;
use rust_decimal::Decimal;
use serde_json::{Value, json};

const ROUNDING: RoundingMethod = RoundingMethod::BankersLegacy;

fn december_sales() -> StoredShopGroupRow {
    StoredShopGroupRow {
        posting_date: NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
        warehouse: "Harbor".into(),
        normal_has_rows: 1,
        normal_qty: Decimal::from(8),
        normal_base_amount: Decimal::new(5600, 2),
        normal_buying_amount: Decimal::new(4200, 2),
        normal_abs_qty_sum: Decimal::from(8),
        normal_abs_base_sum: Decimal::new(5600, 2),
        normal_abs_buying_sum: Decimal::new(4200, 2),
        normal_first_seen_key: Some("1|2025-12-31|100000000000".into()),
        unlinked_return_has_rows: 1,
        unlinked_return_qty: Decimal::from(-2),
        unlinked_return_base_amount: Decimal::new(-1400, 2),
        unlinked_return_buying_amount: Decimal::new(-1050, 2),
        unlinked_return_abs_qty_sum: Decimal::from(2),
        unlinked_return_abs_base_sum: Decimal::new(1400, 2),
        unlinked_return_abs_buying_sum: Decimal::new(1050, 2),
        unlinked_return_first_seen_key: Some("1|2025-12-31|101500000000".into()),
    }
}

fn shop_report(group_by: SummaryGroupBy, returns: bool, scope: Option<&[String]>) -> Vec<Value> {
    let mut qty = 8.0;
    let mut sale = 80.0;
    let mut cost = 50.0;
    let mut credits = [
        LinkedReturnEntry {
            qty: -0.5,
            base_amount: -5.0,
        },
        LinkedReturnEntry {
            qty: -2.5,
            base_amount: -25.0,
        },
    ];
    apply_linked_return_fold(
        &mut qty,
        &mut sale,
        &mut cost,
        6.25,
        &mut credits,
        2,
        ROUNDING,
    );
    assert_eq!((qty, sale, cost), (5.0, 50.0, 31.25));
    assert!(credits.iter().all(|c| c.qty == 0.0 && c.base_amount == 0.0));

    let jan = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let replay = [
        ReplayContribution {
            sales_invoice: "HARBOR-01".into(),
            posting_date: jan,
            warehouse: "Harbor".into(),
            qty: Decimal::try_from(qty).unwrap(),
            base_amount: Decimal::try_from(sale).unwrap(),
            buying_amount: Decimal::try_from(cost).unwrap(),
            first_seen_key: "1|2026-01-01|100000000000".into(),
        },
        ReplayContribution {
            sales_invoice: "DEPOT-01".into(),
            posting_date: jan,
            warehouse: "Depot".into(),
            qty: Decimal::from(3),
            base_amount: Decimal::from(60),
            buying_amount: Decimal::from(72),
            first_seen_key: "1|2026-01-01|110000000000".into(),
        },
    ];
    let result = aggregate_stored_and_replay_rows(
        &[december_sales()],
        &replay,
        group_by,
        returns,
        scope,
        2,
        2,
        false,
    );
    assert!(!result.cap_exceeded);
    format_summary_groups(&result.groups, group_by, Some("USD"), 2, 2, ROUNDING)
}

fn check_amounts(row: &Value, sale: f64, cost: f64, margin: f64) {
    assert_eq!(row["selling_amount"], json!(sale));
    assert_eq!(row["buying_amount"], json!(cost));
    assert_eq!(row["gross_profit"], json!(sale - cost));
    assert_eq!(row["gross_profit_%"], json!(margin));
    assert_eq!(row["currency"], "USD");
}

#[test]
fn both_shops_net_their_own_returns_and_total_margin_is_weighted_by_sales() {
    let rows = shop_report(SummaryGroupBy::Warehouse, true, None);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["warehouse"], "Harbor");
    assert_eq!(rows[0]["qty"], 11.0);
    assert_eq!(rows[0]["avg._selling_rate"], 8.36);
    assert_eq!(rows[0]["valuation_rate"], 5.70);
    check_amounts(
        &rows[0],
        (8.0 - 2.0) * 7.0 + 5.0 * 10.0,
        6.0 * 5.25 + 5.0 * 6.25,
        31.79,
    );
    assert_eq!(rows[1]["warehouse"], "Depot");
    check_amounts(&rows[1], 3.0 * 20.0, 3.0 * 24.0, -20.0);
    assert_eq!(rows[2]["warehouse"], "Total");
    check_amounts(&rows[2], 152.0, 134.75, 11.35);
}

#[test]
fn monthly_report_keeps_year_boundary_and_reconciles_to_invoice_total() {
    let rows = shop_report(SummaryGroupBy::Monthly, true, None);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["monthly"], "Dec 2025");
    check_amounts(&rows[0], 42.0, 31.50, 25.0);
    assert_eq!(rows[1]["monthly"], "Jan 2026");
    check_amounts(&rows[1], 110.0, 103.25, 6.14);
    let total = build_invoice_total_row(
        56.0 - 14.0 + 80.0 - 5.0 - 25.0 + 60.0,
        42.0 - 10.50 + 50.0 - 3.0 * 6.25 + 72.0,
        true,
        Some("USD"),
        2,
        ROUNDING,
    );
    check_amounts(&total.to_json_value(), 152.0, 134.75, 11.35);
    check_amounts(&rows[2], 152.0, 134.75, 11.35);
}

#[test]
fn excluding_unlinked_returns_keeps_linked_credits_and_filters_other_shops() {
    let rows = shop_report(SummaryGroupBy::Warehouse, false, Some(&["Harbor".into()]));
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["warehouse"], "Harbor");
    assert_eq!(rows[0]["qty"], 13.0);
    check_amounts(&rows[0], 106.0, 73.25, 30.90);
    check_amounts(&rows[1], 106.0, 73.25, 30.90);
    let depot = shop_report(SummaryGroupBy::Monthly, true, Some(&["Depot".into()]));
    assert_eq!(depot.len(), 2);
    assert_eq!(depot[0]["monthly"], "Jan 2026");
    check_amounts(&depot[1], 60.0, 72.0, -20.0);
}

#[test]
fn linked_credits_reconcile_to_retained_units_at_discounted_price_and_original_cost() {
    for sold in 1..=8 {
        for returned in 0..=sold {
            for discount_pct in [0, 10, 25, 100] {
                let price_cents = 1200 * (100 - discount_pct) / 100;
                let mut qty = f64::from(sold);
                let mut sale = qty * f64::from(price_cents) / 100.0;
                let mut cost = qty * 6.25;
                let mut credits = vec![
                    LinkedReturnEntry {
                        qty: -1.0,
                        base_amount: -f64::from(price_cents) / 100.0,
                    };
                    returned as usize
                ];
                apply_linked_return_fold(
                    &mut qty,
                    &mut sale,
                    &mut cost,
                    6.25,
                    &mut credits,
                    2,
                    ROUNDING,
                );
                let kept = sold - returned;
                assert_eq!(qty, f64::from(kept));
                assert_eq!((sale * 100.0).round(), f64::from(kept * price_cents));
                assert_eq!(cost * 100.0, f64::from(kept * 625));
                assert!(credits.iter().all(|c| c.qty == 0.0 && c.base_amount == 0.0));
            }
        }
    }
}
