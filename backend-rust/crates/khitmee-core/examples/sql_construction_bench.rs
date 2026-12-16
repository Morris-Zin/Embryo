use chrono::{NaiveDate, NaiveTime};
use khitmee_core::sql_batch::{
    BinUpdate, SalesInvoiceItemInsert, SleInsert, StockEntryDetailInsert, append_bin_update_batch,
    append_sales_invoice_items_batch, append_sle_batch, append_stock_entry_details_batch,
};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::hint::black_box;
use std::time::Instant;

fn dec(units: i64, scale: u32) -> Decimal {
    Decimal::new(units, scale)
}

fn posting_date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()
}

fn posting_time() -> NaiveTime {
    NaiveTime::from_hms_micro_opt(18, 51, 16, 156393).unwrap()
}

fn posting_dt() -> chrono::NaiveDateTime {
    posting_date().and_time(posting_time())
}

fn oracle_stock_queues() -> Vec<String> {
    let root: Value = serde_json::from_str(include_str!("../../../fixtures/oracle_vectors.json"))
        .expect("oracle fixture json");
    let mut queues = Vec::new();
    for sale in root["sale_vectors"].as_array().expect("sale vectors") {
        if sale["case"] == "sale_pos_200_lines" {
            for part in ["sle_head", "sle_tail"] {
                for row in sale["oracle_output"][part].as_array().expect("sle rows") {
                    if let Some(q) = row["stock_queue"].as_str() {
                        queues.push(q.to_string());
                    }
                }
            }
        }
    }
    assert!(!queues.is_empty());
    queues
}

fn row_name(prefix: &str, i: usize) -> String {
    format!("{prefix}{i:04}")
}

fn sale_rows(lines: usize) -> (Vec<SalesInvoiceItemInsert>, Vec<SleInsert>, Vec<BinUpdate>) {
    let queues = oracle_stock_queues();
    let mut items = Vec::with_capacity(lines);
    let mut sles = Vec::with_capacity(lines);
    let mut bins = Vec::with_capacity(lines);
    for i in 0..lines {
        let item_code = format!("KM-{i:05}");
        let item_name = format!("Phsar Select Frozen {i:05}");
        let detail_name = row_name("zsi", i);
        let qty = dec((i % 3 + 1) as i64, 0);
        let rate = dec(49 + (i % 17) as i64, 2);
        let amount = qty * rate;
        items.push(SalesInvoiceItemInsert {
            name: detail_name.clone(),
            parent: "ACC-SINV-2026-317830".to_string(),
            idx: i as i32 + 1,
            barcode: None,
            item_code: item_code.clone(),
            item_name: item_name.clone(),
            description: format!("{item_name} စတိုးဆိုင်အတွက်"),
            item_group: Some("Frozen".to_string()),
            brand: Some("Phsar Select".to_string()),
            image: String::new(),
            qty,
            stock_uom: "Nos".to_string(),
            uom: "Nos".to_string(),
            conversion_factor: Decimal::ONE,
            stock_qty: qty,
            price_list_rate: rate,
            margin_type: Some(String::new()),
            margin_rate_or_amount: Decimal::ZERO,
            rate_with_margin: rate,
            discount_percentage: Decimal::ZERO,
            discount_amount: Decimal::ZERO,
            rate,
            amount,
            stock_uom_rate: rate,
            income_account: "Sales - KMD".to_string(),
            expense_account: "Cost of Goods Sold - KMD".to_string(),
            warehouse: "Shop 1 - KMD".to_string(),
            incoming_rate: dec(39 + (i % 13) as i64, 2),
            actual_qty: dec(1000 + i as i64, 0),
            company_total_stock: Some(dec(1000 + i as i64, 0)),
            cost_center: "Main - KMD".to_string(),
            grant_commission: 1,
        });
        let consumed = dec(39 + (i % 13) as i64, 2);
        sles.push(SleInsert {
            name: row_name("zsl", i),
            item_code,
            warehouse: "Shop 1 - KMD".to_string(),
            posting_date: posting_date(),
            posting_time: posting_time(),
            posting_datetime: posting_dt(),
            voucher_type: "Sales Invoice".to_string(),
            voucher_no: "ACC-SINV-2026-317830".to_string(),
            voucher_detail_no: detail_name,
            actual_qty: -qty,
            qty_after_transaction: dec(997 + i as i64, 0),
            incoming_rate: Decimal::ZERO,
            outgoing_rate: consumed,
            valuation_rate: consumed,
            stock_value: dec(39_000 + i as i64, 2),
            stock_value_difference: -(qty * consumed),
            stock_queue: queues[i % queues.len()].clone(),
            company: "Khit Me Distribution".to_string(),
            stock_uom: "Nos".to_string(),
            fiscal_year: "2026".to_string(),
        });
        bins.push(BinUpdate {
            bin_name: format!("BIN-{i:05}"),
            actual_qty: dec(997 + i as i64, 0),
            stock_value: dec(39_000 + i as i64, 2),
            valuation_rate: consumed,
            projected_qty: dec(997 + i as i64, 0),
            stock_uom: "Nos".to_string(),
        });
    }
    (items, sles, bins)
}

fn transfer_rows(lines: usize) -> (Vec<StockEntryDetailInsert>, Vec<SleInsert>, Vec<BinUpdate>) {
    let queues = oracle_stock_queues();
    let mut details = Vec::with_capacity(lines);
    let mut sles = Vec::with_capacity(lines * 2);
    let mut bins = Vec::with_capacity(lines * 2);
    for i in 0..lines {
        let item_code = format!("KM-{i:05}");
        let detail_name = row_name("ztd", i);
        let qty = dec((i % 3 + 1) as i64, 0);
        let rate = dec(39 + (i % 13) as i64, 2);
        let amount = qty * rate;
        details.push(StockEntryDetailInsert {
            name: detail_name.clone(),
            parent: "MAT-STE-2026-08216".to_string(),
            idx: i as i32 + 1,
            barcode: None,
            s_warehouse: "Dist Hub 1 - KMD".to_string(),
            t_warehouse: "Shop 1 - KMD".to_string(),
            item_code: item_code.clone(),
            item_name: format!("Phsar Select Frozen {i:05}"),
            description: format!("Phsar Select Frozen {i:05} စတိုးဆိုင်အတွက်"),
            item_group: Some("Frozen".to_string()),
            qty,
            transfer_qty: qty,
            uom: "Nos".to_string(),
            stock_uom: "Nos".to_string(),
            conversion_factor: Decimal::ONE,
            basic_rate: rate,
            valuation_rate: rate,
            basic_amount: amount,
            amount,
            expense_account: "Stock Adjustment - KMD".to_string(),
            cost_center: "Main - KMD".to_string(),
        });
        for (outgoing, warehouse) in [(true, "Dist Hub 1 - KMD"), (false, "Shop 1 - KMD")] {
            sles.push(SleInsert {
                name: row_name(if outgoing { "zso" } else { "zsi" }, i),
                item_code: item_code.clone(),
                warehouse: warehouse.to_string(),
                posting_date: posting_date(),
                posting_time: posting_time(),
                posting_datetime: posting_dt(),
                voucher_type: "Stock Entry".to_string(),
                voucher_no: "MAT-STE-2026-08216".to_string(),
                voucher_detail_no: detail_name.clone(),
                actual_qty: if outgoing { -qty } else { qty },
                qty_after_transaction: dec(997 + i as i64, 0),
                incoming_rate: if outgoing { Decimal::ZERO } else { rate },
                outgoing_rate: if outgoing { rate } else { Decimal::ZERO },
                valuation_rate: rate,
                stock_value: dec(39_000 + i as i64, 2),
                stock_value_difference: if outgoing { -amount } else { amount },
                stock_queue: queues[(i + usize::from(!outgoing)) % queues.len()].clone(),
                company: "Khit Me Distribution".to_string(),
                stock_uom: "Nos".to_string(),
                fiscal_year: "2026".to_string(),
            });
            bins.push(BinUpdate {
                bin_name: format!("BIN-{}-{i:05}", if outgoing { "S" } else { "T" }),
                actual_qty: dec(997 + i as i64, 0),
                stock_value: dec(39_000 + i as i64, 2),
                valuation_rate: rate,
                projected_qty: dec(997 + i as i64, 0),
                stock_uom: "Nos".to_string(),
            });
        }
    }
    (details, sles, bins)
}

fn render_sale_batch(
    lines: usize,
    items: &[SalesInvoiceItemInsert],
    sles: &[SleInsert],
    bins: &[BinUpdate],
) -> String {
    let mut sql = String::with_capacity(4096 + lines * 640);
    append_sales_invoice_items_batch(&mut sql, posting_dt(), "Administrator", items);
    append_sle_batch(&mut sql, posting_dt(), "Administrator", sles);
    append_bin_update_batch(&mut sql, posting_dt(), "Administrator", bins);
    sql
}

fn render_transfer_batch(
    lines: usize,
    details: &[StockEntryDetailInsert],
    sles: &[SleInsert],
    bins: &[BinUpdate],
) -> String {
    let mut sql = String::with_capacity(4096 + lines * 960);
    append_stock_entry_details_batch(&mut sql, posting_dt(), "Administrator", details);
    append_sle_batch(&mut sql, posting_dt(), "Administrator", sles);
    append_bin_update_batch(&mut sql, posting_dt(), "Administrator", bins);
    sql
}

fn digest(sql: &str) -> String {
    hex::encode(Sha256::digest(sql.as_bytes()))
}

fn bench_one(iterations: usize, mut build: impl FnMut() -> String) -> (u128, u128, u128) {
    for _ in 0..20 {
        let sql = black_box(build());
        black_box(sql.len());
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        let sql = black_box(build());
        black_box(sql.len());
        samples.push(started.elapsed().as_nanos());
    }
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    let min = samples[0];
    let mean = samples.iter().sum::<u128>() / samples.len() as u128;
    (median, mean, min)
}

fn case_output(name: &str, iterations: usize, build: impl FnMut() -> String) -> String {
    let mut build = build;
    let sql = build();
    let len = sql.len();
    let sha = digest(&sql);
    drop(sql);
    let (median, mean, min) = bench_one(iterations, build);
    format!(
        "\"{name}\":{{\"median_ns\":{median},\"mean_ns\":{mean},\"min_ns\":{min},\"len\":{len},\"sha256\":\"{sha}\"}}"
    )
}

fn main() {
    let mut lines = 200usize;
    let mut iterations = 300usize;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--lines" => {
                lines = args[i + 1].parse().expect("--lines usize");
                i += 2;
            }
            "--iterations" => {
                iterations = args[i + 1].parse().expect("--iterations usize");
                i += 2;
            }
            other => panic!("unknown argument {other}"),
        }
    }

    let (sale_items, sale_sles, sale_bins) = sale_rows(lines);
    let (transfer_details, transfer_sles, transfer_bins) = transfer_rows(lines);

    let sale = case_output("sale_row_write_batch", iterations, || {
        render_sale_batch(lines, &sale_items, &sale_sles, &sale_bins)
    });
    let sale_items_out = case_output("sale_items_insert", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 420);
        append_sales_invoice_items_batch(&mut sql, posting_dt(), "Administrator", &sale_items);
        sql
    });
    let sale_sles_out = case_output("sale_sle_insert", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 700);
        append_sle_batch(&mut sql, posting_dt(), "Administrator", &sale_sles);
        sql
    });
    let sale_bins_out = case_output("sale_bin_update", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 160);
        append_bin_update_batch(&mut sql, posting_dt(), "Administrator", &sale_bins);
        sql
    });
    let transfer = case_output("transfer_row_write_batch", iterations, || {
        render_transfer_batch(lines, &transfer_details, &transfer_sles, &transfer_bins)
    });
    let transfer_details_out = case_output("transfer_details_insert", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 360);
        append_stock_entry_details_batch(
            &mut sql,
            posting_dt(),
            "Administrator",
            &transfer_details,
        );
        sql
    });
    let transfer_sles_out = case_output("transfer_sle_insert", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 1400);
        append_sle_batch(&mut sql, posting_dt(), "Administrator", &transfer_sles);
        sql
    });
    let transfer_bins_out = case_output("transfer_bin_update", iterations, || {
        let mut sql = String::with_capacity(1024 + lines * 320);
        append_bin_update_batch(&mut sql, posting_dt(), "Administrator", &transfer_bins);
        sql
    });

    println!(
        "{{\"schema\":1,\"lines\":{lines},\"iterations\":{iterations},{sale},{sale_items_out},{sale_sles_out},{sale_bins_out},{transfer},{transfer_details_out},{transfer_sles_out},{transfer_bins_out}}}"
    );
}
