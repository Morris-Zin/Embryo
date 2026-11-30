use khitmee_posting_kernel::{
    Opening, OpeningItem, PostingError, Sale, SaleLine, StockLayer, Store,
};
use proptest::prelude::*;
use std::sync::{Arc, Barrier};
use tempfile::tempdir;

fn fixture(qty: i64) -> Opening {
    Opening {
        warehouse: "shop".into(),
        actors: vec!["one".into(), "two".into()],
        items: (0..2)
            .map(|i| OpeningItem {
                item_code: i.to_string(),
                rate_cents: 125 + i,
                layers: vec![StockLayer {
                    qty,
                    cost_cents: 83 + i,
                }],
            })
            .collect(),
    }
}

fn sale(actor: &str, id: &str, quantities: [i64; 2]) -> Sale {
    Sale {
        actor: actor.into(),
        client_id: id.into(),
        warehouse: "shop".into(),
        customer: "cash customer".into(),
        lines: quantities
            .into_iter()
            .enumerate()
            .filter(|&(_, qty)| qty != 0)
            .map(|(i, qty)| SaleLine {
                item_code: i.to_string(),
                qty,
            })
            .collect(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn ordered_submissions_match_stock_and_cash_conservation(
        available in 1_i64..30,
        schedule in prop::collection::vec((any::<bool>(), 0..7_u8, 1_i64..10, 0_i64..10), 1..40),
    ) {
        let mut store = Store::open(":memory:").unwrap();
        store.seed(&fixture(available)).unwrap();
        let mut remaining = [available; 2];
        let mut committed = std::collections::HashMap::new();
        let mut sequence = 0;
        for (second_actor, id, a, b) in schedule {
            let actor = if second_actor { "two" } else { "one" };
            let quantities = [a, b];
            let order = sale(actor, &id.to_string(), quantities);
            let result = store.submit(&order);
            if let Some((prior_quantities, receipt)) = committed.get(&(second_actor, id)) {
                if prior_quantities == &quantities {
                    prop_assert_eq!(&result.unwrap(), receipt);
                } else {
                    prop_assert!(matches!(result, Err(PostingError::IdempotencyConflict)));
                }
            } else if a > remaining[0] || b > remaining[1] {
                prop_assert!(matches!(result, Err(PostingError::InsufficientStock(_))));
            } else {
                sequence += 1;
                let receipt = result.unwrap();
                prop_assert_eq!(receipt.sequence, sequence);
                prop_assert_eq!(receipt.total_cents, 125 * a + 126 * b);
                prop_assert_eq!(receipt.paid_cents, receipt.total_cents);
                let debits = receipt.journal.iter().map(|row| row.debit_cents).sum::<i64>();
                let credits = receipt.journal.iter().map(|row| row.credit_cents).sum::<i64>();
                prop_assert_eq!(debits, credits);
                prop_assert_eq!(debits, 2 * receipt.total_cents + 83 * a + 84 * b);
                for (index, qty) in quantities.into_iter().enumerate() {
                    remaining[index] -= qty;
                    if qty != 0 {
                        let movement = receipt.stock.iter()
                            .find(|row| row.item_code == index.to_string()).unwrap();
                        let cost = 83 + index as i64;
                        prop_assert_eq!(movement.qty_delta, -qty);
                        prop_assert_eq!(movement.qty_after, remaining[index]);
                        prop_assert_eq!(movement.value_delta_cents, -qty * cost);
                        prop_assert_eq!(movement.value_after_cents, remaining[index] * cost);
                    }
                }
                committed.insert((second_actor, id), (quantities, receipt));
            }
        }
    }

    #[test]
    fn fifo_matches_individual_unit_costs(
        initial in prop::collection::vec((1_usize..6, 1_i64..10000), 1..9),
        quantities in prop::collection::vec(1_usize..10, 1..25),
    ) {
        let mut store = Store::open(":memory:").unwrap();
        let mut opening = fixture(1);
        opening.items[0].layers = initial.iter().map(|&(qty, cost_cents)| {
            StockLayer { qty: qty as i64, cost_cents }
        }).collect();
        store.seed(&opening).unwrap();
        let unit_costs: Vec<_> = initial.into_iter().flat_map(|(n, cost)| vec![cost; n]).collect();
        let mut offset = 0;
        for (index, qty) in quantities.into_iter().enumerate() {
            let result = store.submit(&sale("one", &index.to_string(), [qty as i64, 0]));
            if offset + qty > unit_costs.len() {
                prop_assert!(matches!(result, Err(PostingError::InsufficientStock(_))));
                continue;
            }
            let next = offset + qty;
            let receipt = result.unwrap();
            let movement = &receipt.stock[0];
            prop_assert_eq!(movement.value_delta_cents, -unit_costs[offset..next].iter().sum::<i64>());
            prop_assert_eq!(movement.value_after_cents, unit_costs[next..].iter().sum::<i64>());
            prop_assert_eq!(movement.qty_after, (unit_costs.len() - next) as i64);
            let actual_remaining: Vec<_> = movement.layers_after.iter()
                .flat_map(|layer| vec![layer.cost_cents; layer.qty as usize]).collect();
            prop_assert_eq!(actual_remaining.as_slice(), &unit_costs[next..]);
            offset = next;
        }
    }
}

#[test]
fn failed_final_line_rolls_back_every_prior_line_and_preserves_sequence() {
    let mut store = Store::open(":memory:").unwrap();
    let mut opening = fixture(10);
    opening.items[0].layers = vec![
        StockLayer {
            qty: 2,
            cost_cents: 47,
        },
        StockLayer {
            qty: 8,
            cost_cents: 113,
        },
    ];
    store.seed(&opening).unwrap();
    assert!(matches!(
        store.submit(&sale("one", "request", [9, 11])),
        Err(PostingError::InsufficientStock(_))
    ));
    let receipt = store.submit(&sale("one", "request", [10, 10])).unwrap();
    assert_eq!(receipt.sequence, 1);
    assert!(receipt.stock.iter().all(|row| row.qty_after == 0));
    assert_eq!(receipt.stock[0].value_delta_cents, -998);
    assert!(receipt.stock[0].layers_after.is_empty());
}

#[test]
fn duplicate_submit_after_reopen_returns_the_original_receipt() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let mut store = Store::open(&path).unwrap();
    store.seed(&fixture(10)).unwrap();
    let order = sale("one", "request", [10, 10]);
    let receipt = store.submit(&order).unwrap();
    drop(store);
    let mut store = Store::open(path).unwrap();
    assert_eq!(store.submit(&order).unwrap(), receipt);
    assert!(matches!(
        store.submit(&sale("other", "request", [10, 10])),
        Err(PostingError::AccessDenied)
    ));
}

#[test]
fn concurrent_cashiers_cannot_both_consume_the_same_stock() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    Store::open(&path).unwrap().seed(&fixture(10)).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let join_handles: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|actor| {
            let mut store = Store::open(&path).unwrap();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                store.submit(&sale(actor, "same-client-supplied-key", [10, 10]))
            })
        })
        .collect();
    let outcomes: Vec<_> = join_handles
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outcomes
            .iter()
            .filter(|result| matches!(result, Err(PostingError::InsufficientStock(_))))
            .count(),
        1
    );
}
