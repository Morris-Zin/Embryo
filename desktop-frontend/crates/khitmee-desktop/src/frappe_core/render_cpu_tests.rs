use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const SALES_INVOICE: &str = "Sales Invoice";

const DEPENDS_ON: [&str; 16] = [
    "customer", "eval:doc.docstatus==0", "is_pos", "eval:(doc.is_pos && doc.is_consolidated)",
    "eval: !doc.is_debit_note", "eval:doc.return_against || doc.is_debit_note",
    "eval: doc.is_return && doc.return_against", "eval:doc.items.every((item) => !item.dn_detail)",
    "eval: doc.is_internal_customer && doc.update_stock", "eval:!doc.disable_rounded_total",
    "eval: doc.apply_discount_on == \"Grand Total\"", "packed_items",
    "eval:doc.total_billing_amount > 0 || doc.total_billing_hours > 0", "eval:doc.is_pos===1",
    "eval: doc.is_pos || doc.redeem_loyalty_points", "eval:(!doc.is_pos && !doc.is_return)",
];

fn sales_invoice_meta() -> Value {
    if let Ok(path) = std::env::var("KHITMEE_RENDER_META") {
        return serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    }
    let kinds = ["Link", "Check", "Currency", "Data", "Float", "Date", "Small Text", "Select"];
    let mut fields = vec![
        json!({"fieldname": "customer", "fieldtype": "Link", "options": "Customer", "label": "Customer"}),
        json!({"fieldname": "items", "fieldtype": "Table", "options": "Sales Invoice Item", "label": "Items"}),
    ];
    for tab in 0..5 {
        fields.push(json!({"fieldname": format!("tab_{tab}"), "fieldtype": "Tab Break", "label": format!("Tab {tab}")}));
        for section in 0..8 {
            let index = tab * 8 + section;
            fields.push(json!({"fieldname": format!("section_{index}"), "fieldtype": "Section Break",
                "depends_on": DEPENDS_ON[index % DEPENDS_ON.len()]}));
            for column in 0..2 {
                fields.push(json!({"fieldname": format!("column_{index}_{column}"), "fieldtype": "Column Break"}));
                for field in 0..3 {
                    let position = index * 6 + column * 3 + field;
                    let mut docfield = json!({"fieldname": format!("field_{position}"),
                        "fieldtype": kinds[position % kinds.len()], "label": format!("Field {position}")});
                    if position % 2 == 0 {
                        docfield["depends_on"] = json!(DEPENDS_ON[position % DEPENDS_ON.len()]);
                    }
                    fields.push(docfield);
                }
            }
        }
    }
    let mut item_fields = ["item_code", "qty", "rate", "amount", "warehouse"].iter()
        .zip(["Link", "Float", "Currency", "Currency", "Link"])
        .map(|(name, kind)| json!({"fieldname": name, "fieldtype": kind, "label": name, "in_list_view": 1,
            "options": match *name { "item_code" => "Item", "warehouse" => "Warehouse", _ => "currency" }}))
        .collect::<Vec<_>>();
    item_fields.extend((0..115).map(|index| json!({"fieldname": format!("item_field_{index}"),
        "fieldtype": kinds[index % kinds.len()], "label": format!("Item Field {index}")})));
    json!({"docs": [
        {"doctype": "DocType", "name": SALES_INVOICE, "is_submittable": 1, "fields": fields},
        {"doctype": "DocType", "name": "Sales Invoice Item", "istable": 1, "fields": item_fields},
    ]})
}

fn sales_invoice(rows: usize) -> Value {
    let items = (0..rows).map(|index| json!({
        "doctype": "Sales Invoice Item", "name": format!("row-{index}"), "idx": index + 1,
        "parent": "SINV-0001", "parentfield": "items", "parenttype": SALES_INVOICE,
        "item_code": format!("ITEM-{index:04}"), "item_name": format!("Item {index}"),
        "description": format!("Item {index} description"), "uom": "Nos", "stock_uom": "Nos",
        "qty": 2, "stock_qty": 2, "conversion_factor": 1, "rate": 1500 + index, "amount": 2 * (1500 + index),
        "base_rate": 1500 + index, "base_amount": 2 * (1500 + index), "net_rate": 1500 + index,
        "net_amount": 2 * (1500 + index), "price_list_rate": 1500 + index,
        "warehouse": "Stores - KM", "income_account": "Sales - KM", "cost_center": "Main - KM",
        "expense_account": "Cost of Goods Sold - KM",
    })).collect::<Vec<_>>();
    json!({
        "doctype": SALES_INVOICE, "name": "SINV-0001", "docstatus": 0, "owner": "Administrator",
        "naming_series": "ACC-SINV-.YYYY.-", "customer": "Walk-in", "customer_name": "Walk-in",
        "company": "Khitmee", "posting_date": "2026-12-01", "due_date": "2026-12-01",
        "currency": "MMK", "conversion_rate": 1, "selling_price_list": "Standard Selling",
        "price_list_currency": "MMK", "plc_conversion_rate": 1, "update_stock": 1,
        "set_warehouse": "Stores - KM", "debit_to": "Debtors - KM", "items": items,
        "total_qty": 2 * rows, "total": 3000 * rows, "net_total": 3000 * rows,
        "grand_total": 3000 * rows, "rounded_total": 3000 * rows, "outstanding_amount": 3000 * rows,
        "taxes": [], "payments": [], "status": "Draft",
    })
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

#[test]
#[ignore = "timing receipt; run with --profile verify -- --ignored --nocapture"]
fn receipt_sales_invoice_form_repaint_cpu() {
    i_slint_backend_testing::init_no_event_loop();
    {
        let server = DeskServer::new(|_| DeskReply::json(json!({})));
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes[0] = SALES_INVOICE.into();
        state.frappe_current_document = "SINV-0001".into();
        state.frappe_boot.as_mut().unwrap()["user"]["can_write"] = json!([SALES_INVOICE]);
        state.frappe_metadata.insert(SALES_INVOICE.into(), sales_invoice_meta());
        for rows in [20, 200] {
            state.frappe_current_document_payload = Some(sales_invoice(rows));
            state.desk_loads.form_extras = Some(Default::default());
            super::super::form::render_frappe_form(app, &mut state, false);
            let samples = (0..20).map(|_| {
                let started = Instant::now();
                super::super::form::repaint_frappe_form(app, &mut state);
                started.elapsed()
            }).collect::<Vec<_>>();
            println!("form repaint {rows} rows: median {:.2} ms", median(samples).as_secs_f64() * 1000.0);
        }
    }
}
