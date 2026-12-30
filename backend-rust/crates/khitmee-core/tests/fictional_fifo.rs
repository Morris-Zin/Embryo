use khitmee_core::valuation::{
    ValuationContext, WarehouseValuationState, compute_stock_qty, process_incoming,
    process_outgoing,
};
use khitmee_proto::{FallbackReason, RoundingMethod, ValuationMethod};
use rust_decimal::Decimal;

const FIFO: ValuationContext = ValuationContext {
    valuation_method: ValuationMethod::Fifo,
    currency_precision: 2,
    float_precision: 3,
    rounding_method: RoundingMethod::BankersLegacy,
};

fn cents(n: i64) -> Decimal {
    Decimal::new(n, 2)
}

#[test]
fn every_sale_size_matches_individually_priced_units_from_three_lots() {
    let rates = [0, 129, 375, 840];
    for a in rates {
        for b in rates {
            for c in rates {
                let units = [a, a, b, b, b, c, c, c, c];
                let mut stock = WarehouseValuationState::empty();
                for (qty, rate) in [(2, a), (3, b), (4, c)] {
                    let receipt =
                        process_incoming(&mut stock, qty.into(), cents(rate), FIFO).unwrap();
                    assert_eq!(
                        receipt.stock_value_difference.round_dp(9),
                        cents(qty * rate)
                    );
                }
                assert_eq!(stock.stock_value, cents(units.iter().sum()));

                for sold in 1..=units.len() {
                    let mut trial = stock.clone();
                    let qty = Decimal::from(sold);
                    let sale = process_outgoing(&mut trial, qty, FIFO).unwrap();
                    let cost = cents(units[..sold].iter().sum());
                    let on_hand = cents(units[sold..].iter().sum());
                    let remaining = Decimal::from(units.len() - sold);
                    let case = format!("unit costs (cents)={units:?}, sold={sold}");
                    assert_eq!(sale.actual_qty, -qty, "{case}");
                    assert_eq!(sale.qty_after_transaction, remaining, "{case}");
                    assert_eq!(sale.stock_value, on_hand, "{case}");
                    assert_eq!(sale.stock_value_difference.round_dp(9), -cost, "{case}");
                    assert_eq!(
                        sale.consumed_unit_rate.round_dp(9),
                        (cost / qty).round_dp(9),
                        "{case}"
                    );
                    if !remaining.is_zero() {
                        assert_eq!(
                            sale.valuation_rate.round_dp(9),
                            (on_hand / remaining).round_dp(9),
                            "{case}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn returned_units_at_original_sale_cost_follow_unsold_units_on_resale() {
    let mut stock = WarehouseValuationState::empty();
    process_incoming(&mut stock, 2.into(), cents(625), FIFO).unwrap();
    process_incoming(&mut stock, 4.into(), cents(850), FIFO).unwrap();
    let original = process_outgoing(&mut stock, 3.into(), FIFO).unwrap();
    let original_cost = 2 * 625 + 850;
    assert_eq!(-original.stock_value_difference, cents(original_cost));
    assert_eq!(original.consumed_unit_rate, cents(original_cost / 3));

    let restock =
        process_incoming(&mut stock, 2.into(), original.consumed_unit_rate, FIFO).unwrap();
    assert_eq!(restock.stock_value_difference, cents(1400));
    assert_eq!(restock.stock_queue_json, "[[3.0, 8.5], [2.0, 7.0]]");

    let mut next_day = WarehouseValuationState::from_prev_sle(
        restock.qty_after_transaction,
        restock.valuation_rate,
        restock.stock_value,
        Some(&restock.stock_queue_json),
    )
    .unwrap();
    let resale = process_outgoing(&mut next_day, 4.into(), FIFO).unwrap();
    assert_eq!(resale.stock_value_difference, -cents(3 * 850 + 700));
    assert_eq!(resale.stock_value, cents(700));
    assert_eq!(resale.stock_queue_json, "[[1.0, 7.0]]");
}

#[test]
fn fractional_packs_cost_only_the_units_consumed_from_each_lot() {
    let mut stock = WarehouseValuationState::empty();
    let qty = compute_stock_qty(
        Decimal::new(125, 3),
        12.into(),
        FIFO.float_precision,
        FIFO.rounding_method,
    );
    assert_eq!(qty, Decimal::new(15, 1));
    process_incoming(&mut stock, qty, cents(440), FIFO).unwrap();
    process_incoming(&mut stock, Decimal::new(75, 2), cents(680), FIFO).unwrap();
    let sale = process_outgoing(&mut stock, 2.into(), FIFO).unwrap();
    assert_eq!(sale.stock_value_difference, -cents(660 + 340));
    assert_eq!(sale.consumed_unit_rate, cents(500));
    assert_eq!(sale.qty_after_transaction, Decimal::new(25, 2));
    assert_eq!(sale.stock_value, cents(170));
}

#[test]
fn half_cent_receipt_and_depletion_leave_no_value_for_the_next_lot() {
    for (rounding_method, expected_cents) in [
        (RoundingMethod::BankersLegacy, 13),
        (RoundingMethod::Bankers, 12),
        (RoundingMethod::Commercial, 13),
    ] {
        let ctx = ValuationContext {
            rounding_method,
            ..FIFO
        };
        let mut stock = WarehouseValuationState::empty();
        let qty = Decimal::new(125, 3);
        let receipt = process_incoming(&mut stock, qty, Decimal::ONE, ctx).unwrap();
        assert_eq!(receipt.stock_value, cents(expected_cents));
        let sale = process_outgoing(&mut stock, qty, ctx).unwrap();
        assert_eq!(sale.stock_value_difference, -cents(expected_cents));
        assert_eq!(sale.stock_value, Decimal::ZERO);
        let next_lot = process_incoming(&mut stock, 2.into(), cents(325), ctx).unwrap();
        assert_eq!(next_lot.stock_queue_json, "[[2.0, 3.25]]");
        assert_eq!(next_lot.stock_value_difference, cents(650));
    }
}

#[test]
fn insufficient_fifo_layers_do_not_mutate_available_stock() {
    let mut stock = WarehouseValuationState::from_prev_sle(
        5.into(),
        4.into(),
        20.into(),
        Some("[[1.0, 2.0], [2.0, 5.0]]"),
    )
    .unwrap();
    let before = stock.clone();
    assert_eq!(
        process_outgoing(&mut stock, 4.into(), FIFO).unwrap_err(),
        FallbackReason::NegativeStockOrZeroBalance,
    );
    assert_eq!(stock.stock_queue, before.stock_queue);
    assert_eq!(stock.qty_after_transaction, before.qty_after_transaction);
    assert_eq!(stock.stock_value, before.stock_value);
    assert_eq!(stock.prev_stock_value, before.prev_stock_value);
    assert_eq!(stock.valuation_rate, before.valuation_rate);
}
