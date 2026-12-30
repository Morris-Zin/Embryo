use khitmee_profit::{
    invoice_detail::build_invoice_total_row,
    summary::{SummaryGroup, SummaryGroupBy, format_summary_groups},
};
use khitmee_proto::RoundingMethod;
use rust_decimal::Decimal;

#[test]
fn offsetting_shop_sales_do_not_inflate_margin_on_zero_revenue() {
    let groups = [("A", 10, 5), ("B", 20, 15), ("C", -30, -10)]
        .into_iter()
        .map(|(warehouse, sale, cost)| {
            let mut group = SummaryGroup::new(warehouse.to_string());
            group.qty = Decimal::from(if sale < 0 { -1 } else { 1 });
            group.base_amount = Decimal::new(sale, 2);
            group.buying_amount = Decimal::new(cost, 2);
            (warehouse.to_string(), group)
        })
        .collect();
    let rows = format_summary_groups(
        &groups,
        SummaryGroupBy::Warehouse,
        Some("USD"),
        2,
        2,
        RoundingMethod::BankersLegacy,
    );
    let total = rows.last().unwrap();
    assert_eq!(total["gross_profit_%"], 0.0, "{total}");
    assert_eq!(total["selling_amount"], 0.0);
    assert_eq!(total["gross_profit"], -0.10);
}

#[test]
fn offsetting_invoices_do_not_inflate_margin_on_zero_revenue() {
    let total = build_invoice_total_row(
        0.10 + 0.20 - 0.30,
        0.05 + 0.15 - 0.10,
        true,
        Some("USD"),
        2,
        RoundingMethod::BankersLegacy,
    );
    assert_eq!(total.gross_profit_percent, 0.0);
    assert_eq!(total.selling_amount, 0.0);
    assert_eq!(total.gross_profit, -0.10);
    let offset = 0.10 + 0.20 - 0.30;
    let reversed = build_invoice_total_row(
        offset,
        offset,
        true,
        Some("USD"),
        2,
        RoundingMethod::BankersLegacy,
    );
    assert_eq!(reversed.buying_amount, 0.0);
    assert_eq!(reversed.gross_profit, 0.0);
}

#[test]
fn one_cent_of_net_revenue_still_has_a_margin() {
    for (sale, expected_percent) in [(0.01, -900.0), (-0.01, -1100.0)] {
        let total = build_invoice_total_row(
            sale,
            0.10,
            true,
            Some("USD"),
            2,
            RoundingMethod::BankersLegacy,
        );
        assert_eq!(total.gross_profit_percent, expected_percent);
        assert_eq!(total.selling_amount, sale);
    }
}
