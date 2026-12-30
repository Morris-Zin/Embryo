use chrono::NaiveDate;
use khitmee_core::{
    gl_ple::{PendingGlEntry, SaleGlLine, SaleGlSpec, build_sale_gl_and_ple},
    rounding::round_based_on_smallest_currency_fraction,
    valuation::{ValuationContext, WarehouseValuationState, process_incoming, process_outgoing},
};
use khitmee_proto::{RoundingMethod, ValuationMethod};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

fn cents(n: i64) -> Decimal {
    Decimal::new(n, 2)
}

fn line(sales: i64, change: Decimal) -> SaleGlLine {
    SaleGlLine {
        income_account: "Sales".into(),
        expense_account: "COGS".into(),
        warehouse_account: "Goods".into(),
        cost_center: "Market".into(),
        base_net_amount: cents(sales),
        stock_value_difference: change,
    }
}

fn invoice(name: &str, customer: &str, lines: Vec<SaleGlLine>, cash: bool) -> SaleGlSpec {
    let day = NaiveDate::from_ymd_opt(2026, 2, 3).unwrap();
    let total = lines.iter().map(|line| line.base_net_amount).sum();
    SaleGlSpec {
        company: "Juniper Stationery".into(),
        currency: "USD".into(),
        fiscal_year: "2026".into(),
        posting_date: day,
        due_date: day,
        invoice_name: name.into(),
        customer: customer.into(),
        debit_to: "Debtors".into(),
        cost_center: "Market".into(),
        round_off_account: Some("Rounding".into()),
        round_off_cost_center: Some("Market".into()),
        payable_total: total,
        base_rounding_adjustment: Decimal::ZERO,
        is_pos: cash,
        mop_account: cash.then(|| "Till".into()),
        paid_amount: if cash { total } else { Decimal::ZERO },
        enable_perpetual_inventory: true,
        currency_precision: 2,
        rounding_method: RoundingMethod::Commercial,
        lines,
    }
}

fn balance(entries: &[PendingGlEntry], account: &str) -> Decimal {
    entries
        .iter()
        .filter(|e| e.account == account)
        .map(|e| e.debit - e.credit)
        .sum()
}

#[test]
fn two_customers_cash_and_credit_reconcile_to_stock_and_profit() {
    let ctx = ValuationContext {
        valuation_method: ValuationMethod::Fifo,
        currency_precision: 2,
        float_precision: 3,
        rounding_method: RoundingMethod::Commercial,
    };
    let mut stock = WarehouseValuationState::empty();
    for (qty, price) in [(4, 125), (6, 160)] {
        let receipt = process_incoming(&mut stock, qty.into(), cents(price), ctx).unwrap();
        assert_eq!(receipt.stock_value_difference, cents(qty * price));
    }
    let mut customers = BTreeMap::<String, Decimal>::new();
    let mut ledger = Vec::new();
    for (name, party, cash, qty, price, expected_cost) in [
        ("S1", "Mira", false, 3, 250, 3 * 125),
        ("S2", "Jae", true, 3, 225, 125 + 2 * 160),
        ("S3", "Jae", false, 1, 150, 160),
        ("S4", "Mira", false, 2, 200, 2 * 160),
    ] {
        let issue = process_outgoing(&mut stock, qty.into(), ctx).unwrap();
        let spec = invoice(
            name,
            party,
            vec![line(qty * price, issue.stock_value_difference)],
            cash,
        );
        let (gl, ple) = build_sale_gl_and_ple(&spec).unwrap();
        let amount = cents(qty * price);
        let received = if cash { amount } else { Decimal::ZERO };
        assert_eq!(balance(&gl, "Debtors"), amount - received, "{name}");
        assert_eq!(balance(&gl, "Till"), received, "{name}");
        assert_eq!(balance(&gl, "Sales"), -amount, "{name}");
        assert_eq!(balance(&gl, "COGS"), cents(expected_cost), "{name}");
        assert_eq!(balance(&gl, "Goods"), -cents(expected_cost), "{name}");
        assert_eq!(ple.len(), if cash { 2 } else { 1 });
        for row in ple {
            assert_eq!(row.party, party);
            assert_eq!(row.against_voucher_no, name);
            assert_eq!(row.amount, row.amount_in_account_currency);
            *customers.entry(row.party).or_default() += row.amount;
        }
        ledger.extend(gl);
    }
    assert_eq!(
        customers,
        BTreeMap::from([("Mira".into(), cents(1150)), ("Jae".into(), cents(150))])
    );
    assert_eq!(balance(&ledger, "Debtors"), cents(1300));
    assert_eq!(balance(&ledger, "Till"), cents(675));
    assert_eq!(stock.qty_after_transaction, Decimal::ONE);
    assert_eq!(stock.stock_value, cents(160));
    assert_eq!(cents(1460) + balance(&ledger, "Goods"), cents(160));
    assert_eq!(
        -balance(&ledger, "Sales") - balance(&ledger, "COGS"),
        cents(675)
    );
}

#[test]
fn income_and_cost_buckets_keep_distinct_cost_centers() {
    let mut third = line(500, -cents(350));
    third.cost_center = "Kiosk".into();
    let spec = invoice(
        "S5",
        "Mira",
        vec![line(425, -cents(300)), line(500, -cents(325)), third],
        false,
    );
    let (gl, _) = build_sale_gl_and_ple(&spec).unwrap();
    for (account, market, kiosk) in [
        ("Sales", -925, -500),
        ("COGS", 625, 350),
        ("Goods", -625, -350),
    ] {
        let rows: Vec<_> = gl.iter().filter(|e| e.account == account).collect();
        assert_eq!(rows.len(), 2);
        for (center, expected) in [("Market", market), ("Kiosk", kiosk)] {
            let entry = rows
                .iter()
                .find(|e| e.cost_center.as_deref() == Some(center))
                .unwrap();
            assert_eq!(entry.debit - entry.credit, cents(expected));
        }
    }
}

#[test]
fn nearest_five_cent_settlement_posts_only_the_difference_to_rounding() {
    for price in 100..=199 {
        for cash in [false, true] {
            let mut spec = invoice("S6", "Mira", vec![line(price, -cents(75))], cash);
            let payable = round_based_on_smallest_currency_fraction(
                cents(price),
                cents(5),
                2,
                spec.rounding_method,
            );
            spec.base_rounding_adjustment = payable - cents(price);
            spec.payable_total = payable;
            if cash {
                spec.paid_amount = payable;
            }
            let (gl, ple) = build_sale_gl_and_ple(&spec).unwrap();
            let expected = cents(((price + 2) / 5) * 5);
            assert_eq!(payable, expected, "price={price}");
            assert_eq!(balance(&gl, "Rounding"), cents(price) - expected);
            assert_eq!(balance(&gl, "Sales"), -cents(price));
            let outstanding = if cash { Decimal::ZERO } else { expected };
            assert_eq!(balance(&gl, "Debtors"), outstanding);
            assert_eq!(
                ple.iter().map(|row| row.amount).sum::<Decimal>(),
                outstanding
            );
        }
    }
}

#[test]
fn one_cent_difference_without_an_adjustment_cannot_be_posted() {
    let mut spec = invoice("S7", "Mira", vec![line(500, -cents(240))], false);
    spec.payable_total += cents(1);
    assert!(build_sale_gl_and_ple(&spec).is_err());
}
