use super::transaction_totals::{
    apply_pricing_rule_on_item, calculate_transaction_totals, TransactionSettings,
};
use khitmee_erp::sysdefaults::SysDefaults;
use serde_json::{json, Value};

fn calculate(mut doc: Value) -> Value {
    let defaults = SysDefaults {
        default_currency: "USD".into(),
        smallest_currency_fraction_value: Some(0.01),
        ..SysDefaults::default()
    };
    let settings = TransactionSettings {
        defaults: &defaults,
        boot: None,
        metadata: None,
    };
    doc["company"] = json!("Juniper Stationery");
    doc["currency"] = json!("USD");
    doc["party_account_currency"] = json!("USD");
    doc["conversion_rate"] = json!(1);
    calculate_transaction_totals(&doc, &settings).unwrap()
}

fn check_cents(row: &Value, field: &str, expected: i64) {
    let actual = row[field].as_f64().unwrap();
    assert!(
        (actual * 100.0 - expected as f64).abs() < 1e-7,
        "{field}={actual}, expected {expected} cents"
    );
}

#[test]
fn purchase_freight_and_supplier_credit_reconcile_to_retained_goods() {
    let purchase = calculate(json!({
        "doctype": "Purchase Invoice", "supplier": "Elm Paper",
        "items": [
            {"item_code": "PAD", "qty": 4, "rate": 1.25},
            {"item_code": "PAD", "qty": 6, "rate": 1.60}
        ],
        "taxes": [{"idx": 1, "charge_type": "Actual", "account_head": "Freight",
            "tax_amount": 2.50, "category": "Total", "add_deduct_tax": "Add"}],
        "paid_amount": 5
    }));
    let credit = calculate(json!({
        "doctype": "Purchase Invoice", "supplier": "Elm Paper", "is_return": 1,
        "items": [{"item_code": "PAD", "qty": -2, "rate": 1.60}]
    }));
    let goods = 4 * 125 + 6 * 160;
    check_cents(&purchase, "net_total", goods);
    check_cents(&purchase, "grand_total", goods + 250);
    check_cents(&purchase, "outstanding_amount", goods + 250 - 500);
    check_cents(&credit, "grand_total", -2 * 160);
    check_cents(&credit, "base_net_total", -2 * 160);
    assert_eq!(credit["total_qty"], -2.0);
}

#[test]
fn list_markup_line_discount_and_invoice_discount_are_applied_once() {
    let defaults = SysDefaults::default();
    let settings = TransactionSettings {
        defaults: &defaults,
        boot: None,
        metadata: None,
    };
    let mut item = json!({"qty": 3, "price_list_rate": 8, "margin_type": "Percentage",
        "margin_rate_or_amount": 25, "discount_percentage": 15});
    apply_pricing_rule_on_item(&mut item, &settings.precision(&Value::Null));
    check_cents(&item, "discount_amount", 150);
    check_cents(&item, "rate", 850);
    let out = calculate(json!({
        "doctype": "Sales Invoice", "customer": "Mira",
        "apply_discount_on": "Net Total", "additional_discount_percentage": 10,
        "items": [item, {"qty": 1, "rate": 4.50}],
        "taxes": [{"idx": 1, "charge_type": "On Net Total", "rate": 5, "account_head": "VAT"}]
    }));
    check_cents(&out, "total", 3 * 850 + 450);
    check_cents(&out, "discount_amount", 300);
    check_cents(&out["items"][0], "net_amount", 2295);
    check_cents(&out["items"][1], "net_amount", 405);
    check_cents(&out, "net_total", 2700);
    check_cents(&out, "total_taxes_and_charges", 135);
    check_cents(&out, "outstanding_amount", 2835);
}

#[test]
fn partial_and_full_credit_notes_reverse_discounted_sales_and_tax() {
    for qty in 1..=8 {
        for returned in 0..=qty {
            let doc = |units: i64| {
                calculate(json!({
                    "doctype": "Sales Invoice", "customer": "Mira", "is_return": i32::from(units < 0),
                    "apply_discount_on": "Net Total", "additional_discount_percentage": 20,
                    "items": [{"qty": units, "rate": 6.25}],
                    "taxes": [{"idx": 1, "charge_type": "On Net Total", "rate": 5, "account_head": "VAT"}]
                }))
            };
            let sale = doc(qty);
            check_cents(&sale, "outstanding_amount", qty * 525);
            if returned > 0 {
                let credit = doc(-returned);
                check_cents(&credit, "net_total", -returned * 500);
                check_cents(&credit, "discount_amount", -returned * 125);
                check_cents(&credit, "total_taxes_and_charges", -returned * 25);
                check_cents(&credit, "grand_total", -returned * 525);
            }
        }
    }
}

#[test]
fn payments_advances_write_off_and_change_update_the_customer_balance() {
    for (paid, change, due) in [(0, 0, 3295), (1000, 0, 2295), (3295, 0, 0), (3500, 205, 0)] {
        let out = calculate(json!({
            "doctype": "Sales Invoice", "customer": "Mira",
            "items": [{"qty": 5, "rate": 8}],
            "advances": [{"allocated_amount": 4.75}, {"allocated_amount": 2.25}],
            "write_off_amount": 0.05, "paid_amount": paid as f64 / 100.0, "change_amount": change as f64 / 100.0,
            "outstanding_amount": 999
        }));
        check_cents(&out, "total_advance", 700);
        check_cents(&out, "outstanding_amount", due);
    }
}

#[test]
fn a_cent_of_discount_across_three_rows_is_neither_lost_nor_tripled() {
    let out = calculate(json!({
        "doctype": "Sales Invoice", "customer": "Jae", "apply_discount_on": "Net Total",
        "discount_amount": 0.01, "items": vec![json!({"qty": 1, "rate": 1}); 3]
    }));
    check_cents(&out, "net_total", 299);
    check_cents(&out, "outstanding_amount", 299);
    let mut amounts: Vec<_> = out["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["net_amount"].as_f64().unwrap())
        .collect();
    amounts.sort_by(f64::total_cmp);
    assert_eq!(amounts, [0.99, 1.0, 1.0]);
}
