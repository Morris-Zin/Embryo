use khitmee_posting_kernel::{
    project_receipt, project_sale, project_transfer, InventoryOperation, InventoryRequest, Opening,
    OpeningItem, PostingError, ReceiptLine, ResolvedReceiptLine, ResolvedSaleLine,
    ResolvedTransferLine, Sale, SaleLine, StockLayer, StockOpening, Store, STOCK_NANOS_PER_CENT,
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
                stock_value_nanos: qty * (83 + i) * STOCK_NANOS_PER_CENT,
                layers: vec![StockLayer {
                    qty,
                    cost: (83 + i) as f64 / 100.0,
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

fn transfer(id: &str, quantities: [i64; 2]) -> InventoryRequest {
    InventoryRequest {
        actor: "one".into(),
        client_id: id.into(),
        warehouse: "shop".into(),
        operation: InventoryOperation::Transfer {
            source: "hub".into(),
            lines: sale("one", id, quantities).lines,
        },
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn sale_projection_requires_fifo_to_match_locked_quantity(
        expected in 1_i64..100,
        wrong_by in 1_i64..100,
    ) {
        let input = fixture(expected).items.remove(0);
        let result = project_sale(vec![ResolvedSaleLine {
            quantity: 1,
            opening_quantity: expected + wrong_by,
            opening: input,
        }]);
        let rejects_mismatch = matches!(result, Err(PostingError::InventoryState));
        prop_assert!(rejects_mismatch);
    }

    #[test]
    fn transfer_projection_rejects_a_mismatch_in_either_locked_balance(
        quantity in 1_i64..100,
        wrong_by in 1_i64..100,
        source_mismatch in any::<bool>(),
    ) {
        let opening = |expected| {
            let row = fixture(quantity).items.remove(0);
            StockOpening {
                quantity: expected,
                stock_value_nanos: row.stock_value_nanos,
                layers: row.layers,
            }
        };
        let result = project_transfer(vec![ResolvedTransferLine {
            item_code: "0".into(),
            quantity: 1,
            source: opening(if source_mismatch { quantity + wrong_by } else { quantity }),
            target: opening(if source_mismatch { quantity } else { quantity + wrong_by }),
        }]);
        let rejects_mismatch = matches!(result, Err(PostingError::InventoryState));
        prop_assert!(rejects_mismatch);
    }

    #[test]
    fn receipt_projection_preserves_prior_layers_and_adds_received_value(
        opening_qty in 0_i64..500,
        received_qty in 1_i64..500,
        opening_rate in 1_i64..1000,
        rate_delta in 0_i64..200,
    ) {
        let incoming_rate = opening_rate + rate_delta;
        let layers: Vec<_> = (opening_qty > 0)
            .then_some(StockLayer { qty: opening_qty, cost: opening_rate as f64 / 100.0 })
            .into_iter()
            .collect();
        let opening_value = opening_qty * opening_rate * STOCK_NANOS_PER_CENT;
        let projected = project_receipt(vec![ResolvedReceiptLine {
            item_code: "0".into(),
            quantity: received_qty,
            incoming_rate: incoming_rate as f64 / 100.0,
            opening: StockOpening {
                quantity: opening_qty,
                stock_value_nanos: opening_value,
                layers,
            },
        }]).unwrap();
        let movement = &projected[0];
        let incoming_value = received_qty * incoming_rate * STOCK_NANOS_PER_CENT;
        prop_assert_eq!(movement.qty_after, opening_qty + received_qty);
        prop_assert_eq!(movement.value_delta_nanos, incoming_value);
        prop_assert_eq!(movement.value_after_nanos, opening_value + incoming_value);
        let expected = vec![opening_rate as f64 / 100.0; opening_qty as usize]
            .into_iter()
            .chain(vec![incoming_rate as f64 / 100.0; received_qty as usize])
            .collect::<Vec<_>>();
        let actual = movement.layers_after.iter()
            .flat_map(|layer| std::iter::repeat_n(layer.cost, layer.qty as usize))
            .collect::<Vec<_>>();
        prop_assert_eq!(actual, expected);
    }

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
                        prop_assert_eq!(movement.value_delta_nanos, -qty * cost * STOCK_NANOS_PER_CENT);
                        prop_assert_eq!(movement.value_after_nanos, remaining[index] * cost * STOCK_NANOS_PER_CENT);
                    }
                }
                committed.insert((second_actor, id), (quantities, receipt));
            }
        }
    }

    #[test]
    fn fifo_matches_individual_unit_costs_and_preserves_the_stored_opening_value(
        initial in prop::collection::vec((1_usize..6, 50_000_000_i64..10_000_000_000), 1..9),
        opening_adjustment in -4_999_999_i64..5_000_000,
        quantities in prop::collection::vec(1_usize..10, 1..25),
    ) {
        let mut store = Store::open(":memory:").unwrap();
        let mut opening = fixture(1);
        opening.items[0].layers = initial.iter().map(|&(qty, cost_nanos)| {
            StockLayer { qty: qty as i64, cost: cost_nanos as f64 / 1e9 }
        }).collect();
        let unit_costs: Vec<_> = initial.into_iter().flat_map(|(n, cost)| vec![cost; n]).collect();
        let mut stored_value = unit_costs.iter().sum::<i64>() + opening_adjustment;
        opening.items[0].stock_value_nanos = stored_value;
        store.seed(&opening).unwrap();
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
            let unrounded = stored_value - unit_costs[offset..next].iter().sum::<i64>();
            let closing_value = if next == unit_costs.len() {
                0
            } else {
                (unrounded + STOCK_NANOS_PER_CENT / 2) / STOCK_NANOS_PER_CENT * STOCK_NANOS_PER_CENT
            };
            prop_assert_eq!(movement.value_delta_nanos, closing_value - stored_value);
            prop_assert_eq!(movement.value_after_nanos, closing_value);
            prop_assert_eq!(movement.qty_after, (unit_costs.len() - next) as i64);
            let actual_remaining: Vec<_> = movement.layers_after.iter()
                .flat_map(|layer| vec![layer.cost; layer.qty as usize]).collect();
            let expected_remaining: Vec<_> =
                unit_costs[next..].iter().map(|&cost| cost as f64 / 1e9).collect();
            prop_assert_eq!(actual_remaining, expected_remaining);
            offset = next;
            stored_value = closing_value;
        }
    }

    #[test]
    fn purchase_transfer_and_sale_reuse_the_same_fifo_state(
        purchase_qty in 2_i64..15,
        transfer_qty in 1_i64..12,
        purchase_rate in 250_i64..1800,
    ) {
        let mut store = Store::open(":memory:").unwrap();
        let mut hub = fixture(10);
        hub.warehouse = "hub".into();
        let opening = &hub.items[0];
        let projected_receipt = project_receipt(vec![ResolvedReceiptLine {
            item_code: "0".into(),
            quantity: purchase_qty,
            incoming_rate: purchase_rate as f64 / 100.0,
            opening: StockOpening {
                quantity: 10,
                stock_value_nanos: opening.stock_value_nanos,
                layers: opening.layers.clone(),
            },
        }]).unwrap();
        store.seed(&hub).unwrap();
        store.seed(&fixture(10)).unwrap();
        let credited = store.post_inventory(&InventoryRequest {
            actor: "one".into(),
            client_id: "purchase".into(),
            warehouse: "hub".into(),
            operation: InventoryOperation::Receive {
                supplier: "supplier".into(),
                lines: vec![ReceiptLine { item_code: "0".into(), qty: purchase_qty, incoming_rate_cents: purchase_rate }],
            },
        }).unwrap();
        prop_assert_eq!(&projected_receipt, &credited.received);
        prop_assert_eq!(credited.received[0].qty_after, 10 + purchase_qty);
        let qty = transfer_qty + 1;
        let hub = &credited.received[0];
        let shop = fixture(10).items.remove(0);
        let projected = project_transfer(vec![ResolvedTransferLine {
            item_code: "0".into(),
            quantity: qty,
            source: StockOpening {
                quantity: hub.qty_after,
                stock_value_nanos: hub.value_after_nanos,
                layers: hub.layers_after.clone(),
            },
            target: StockOpening {
                quantity: 10,
                stock_value_nanos: shop.stock_value_nanos,
                layers: shop.layers,
            },
        }]).unwrap();
        let transfer = transfer("transfer", [qty, 0]);
        let receipt = store.post_inventory(&transfer).unwrap();
        prop_assert_eq!(&projected[0].withdrawn, &receipt.withdrawn[0]);
        prop_assert_eq!(&projected[0].received, &receipt.received[0]);
        prop_assert_eq!(receipt.withdrawn[0].qty_after, 10 + purchase_qty - qty);
        prop_assert_eq!(receipt.received[0].qty_after, 10 + qty);
        let cost = qty.min(10) * 83 + (qty - 10).max(0) * purchase_rate;
        prop_assert_eq!(receipt.withdrawn[0].value_delta_nanos, -cost * STOCK_NANOS_PER_CENT);
        prop_assert_eq!(receipt.received[0].value_delta_nanos, cost * STOCK_NANOS_PER_CENT);
        prop_assert_eq!(store.post_inventory(&transfer).unwrap(), receipt);
        let posted = store.submit(&sale("one", "sale", [qty + 10, 0])).unwrap();
        prop_assert_eq!(posted.stock[0].qty_after, 0);
        prop_assert_eq!(posted.stock[0].value_delta_nanos, -(830 + cost) * STOCK_NANOS_PER_CENT);
    }
}

#[test]
fn failed_transfer_rolls_back_both_warehouses_and_preserves_retry_key() {
    let mut store = Store::open(":memory:").unwrap();
    let mut hub = fixture(10);
    hub.warehouse = "hub".into();
    hub.actors = vec!["one".into()];
    store.seed(&hub).unwrap();
    store.seed(&fixture(10)).unwrap();
    let mut denied = transfer("transfer", [5, 11]);
    denied.actor = "two".into();
    assert!(matches!(
        store.post_inventory(&denied),
        Err(PostingError::AccessDenied)
    ));
    assert!(matches!(
        store.post_inventory(&transfer("transfer", [5, 11])),
        Err(PostingError::InsufficientStock(_))
    ));
    let valid = transfer("transfer", [10, 10]);
    let receipt = store.post_inventory(&valid).unwrap();
    assert!(receipt.withdrawn.iter().all(|row| row.qty_after == 0));
    assert!(receipt.received.iter().all(|row| row.qty_after == 20));
    assert!(matches!(
        store.post_inventory(&transfer("transfer", [9, 10])),
        Err(PostingError::IdempotencyConflict)
    ));
}

#[test]
fn full_purchase_invoice_clears_one_receipt_and_survives_retry() {
    let mut store = Store::open(":memory:").unwrap();
    store.seed(&fixture(10)).unwrap();
    let line = || ReceiptLine {
        item_code: "0".into(),
        qty: 2,
        incoming_rate_cents: 320,
    };
    let bill = |id: &str, supplier: &str| InventoryRequest {
        actor: "two".into(),
        client_id: id.into(),
        warehouse: "shop".into(),
        operation: InventoryOperation::Bill {
            supplier: supplier.into(),
            receipt_actor: "one".into(),
            receipt_client_id: "receipt".into(),
            lines: vec![line()],
        },
    };
    assert!(matches!(
        store.post_inventory(&bill("bill", "supplier")),
        Err(PostingError::InvalidReceipt)
    ));
    let opening = store
        .post_inventory(&InventoryRequest {
            actor: "one".into(),
            client_id: "receipt".into(),
            warehouse: "shop".into(),
            operation: InventoryOperation::Receive {
                supplier: "supplier".into(),
                lines: vec![line()],
            },
        })
        .unwrap();
    assert!(matches!(
        store.post_inventory(&bill("bill", "other")),
        Err(PostingError::InvalidReceipt)
    ));
    let invoice = store.post_inventory(&bill("bill", "supplier")).unwrap();
    assert!(invoice.received.is_empty() && invoice.withdrawn.is_empty());
    assert_eq!(
        invoice.purchase_link.as_ref().unwrap().receipt_client_id,
        "receipt"
    );
    assert_eq!(
        opening.journal[1].credit_cents,
        invoice.journal[0].debit_cents
    );
    assert_eq!(invoice.journal[1].credit_cents, 640);
    assert_eq!(
        store.post_inventory(&bill("bill", "supplier")).unwrap(),
        invoice
    );
    assert!(matches!(
        store.post_inventory(&bill("bill", "different")),
        Err(PostingError::IdempotencyConflict)
    ));
    assert!(matches!(
        store.post_inventory(&bill("another", "supplier")),
        Err(PostingError::AlreadyBilled)
    ));
}

#[test]
fn failed_final_line_rolls_back_every_prior_line_and_preserves_sequence() {
    let mut store = Store::open(":memory:").unwrap();
    let mut opening = fixture(10);
    opening.items[0].layers = vec![
        StockLayer { qty: 2, cost: 0.47 },
        StockLayer { qty: 8, cost: 1.13 },
    ];
    opening.items[0].stock_value_nanos = 998 * STOCK_NANOS_PER_CENT;
    store.seed(&opening).unwrap();
    assert!(matches!(
        store.submit(&sale("one", "request", [9, 11])),
        Err(PostingError::InsufficientStock(_))
    ));
    let receipt = store.submit(&sale("one", "request", [10, 10])).unwrap();
    assert_eq!(receipt.sequence, 1);
    assert!(receipt.stock.iter().all(|row| row.qty_after == 0));
    assert_eq!(
        receipt.stock[0].value_delta_nanos,
        -998 * STOCK_NANOS_PER_CENT
    );
    assert!(receipt.stock[0].layers_after.is_empty());
}

#[test]
fn cost_of_goods_rounds_each_signed_movement_before_merging() {
    let mut store = Store::open(":memory:").unwrap();
    let mut opening = fixture(1);
    for item in &mut opening.items {
        item.stock_value_nanos = 15_000_000;
        item.layers[0].cost = 0.015;
    }
    store.seed(&opening).unwrap();
    let receipt = store.submit(&sale("one", "boundary", [1, 1])).unwrap();
    assert_eq!(receipt.stock[0].value_delta_nanos, -15_000_000);
    assert_eq!(receipt.stock[1].value_delta_nanos, -15_000_000);
    assert_eq!(receipt.journal[4].debit_cents, 2);
    assert_eq!(receipt.journal[5].credit_cents, 2);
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
fn transfer_rate_with_sub_nanounit_digits_survives_reopening_and_sale() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let mut opening = fixture(4);
    let transfer_rate = 2.2016666666666667;
    opening.items[0].layers[0].cost = transfer_rate;
    opening.items[0].stock_value_nanos = 881 * STOCK_NANOS_PER_CENT;
    Store::open(&path).unwrap().seed(&opening).unwrap();
    let receipt = Store::open(&path)
        .unwrap()
        .submit(&sale("one", "transfer-rate", [1, 0]))
        .unwrap();
    assert_eq!(
        receipt.stock[0].layers_after[0].cost.to_bits(),
        transfer_rate.to_bits()
    );
    assert_eq!(
        receipt.stock[0].value_after_nanos,
        661 * STOCK_NANOS_PER_CENT
    );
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
