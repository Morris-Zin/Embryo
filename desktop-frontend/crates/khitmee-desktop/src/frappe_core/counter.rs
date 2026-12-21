// Khitmee Desktop native Frappe rendering engine.
use crate::*;
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::counter_sale::{SaleTermSettings, SaleTerms};
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::ErpClient;
use slint::{ModelRc, SharedString, VecModel};
use std::collections::HashMap;
#[cfg(feature = "encrypted-catalog")]
use std::env;
use std::rc::Rc;

#[derive(serde::Deserialize)]
pub(crate) struct SeedItemFixture {
    pub(crate) barcode: String,
    pub(crate) item_code: String,
    pub(crate) item_name: String,
    pub(crate) rate: f64,
    pub(crate) uom: String,
}

pub(crate) fn seed_fixture_items() -> Vec<CatalogItem> {
    let rows: Vec<SeedItemFixture> =
        serde_json::from_str(include_str!("../../../../fixtures/smoke-items.json"))
            .expect("valid smoke item fixture");
    rows.into_iter()
        .map(|row| {
            let actual_qty = if row.item_code == "KM-00001" {
                485.0
            } else {
                500.0
            };
            CatalogItem {
                barcode: (!row.barcode.is_empty()).then(|| row.barcode.clone()),
                barcode_text: (!row.barcode.is_empty()).then(|| row.barcode.clone()),
                barcodes: (!row.barcode.is_empty()).then(|| vec![row.barcode.clone()]).unwrap_or_default(),
                item_code: row.item_code,
                item_name: Some(row.item_name),
                stock_uom: Some(row.uom),
                item_group: Some("Smoke fixture".into()),
                brand: Some("Khitmee".into()),
                rate: row.rate,
                actual_qty,
                modified: Some("2026-11-27 00:00:00.000000".into()),
                deleted: false,
            }
        })
        .collect()
}

pub(crate) fn fixture_catalog(rows: usize) -> Vec<CatalogItem> {
    let burmese = [
        "ဆန်၀ါး ၅ ကီလို",
        "နံနံပင်ခြောက်",
        "ကြက်ဥ အကြီး ၁၀ လုံး",
        "နို့ဆီ ၁ လိတာ",
        "မန်ကျည်းသီး အေးမြသီး",
    ];
    let seed_rows = seed_fixture_items();
    (0..rows)
        .map(|index| {
            if let Some(row) = seed_rows.get(index) {
                return row.clone();
            }
            let code = format!("ITEM-{index:06}");
            let is_burmese = index % 997 == 0;
            let name = if is_burmese {
                format!("{} {}", burmese[(index / 997) % burmese.len()], index)
            } else {
                let groups = ["Grocery", "Tools", "Beverage", "Household", "Stationery"];
                format!(
                    "{} {} pack {}",
                    groups[index % groups.len()],
                    if index % 2 == 0 {
                        "retail"
                    } else {
                        "wholesale"
                    },
                    index
                )
            };
            let barcode = if index % 10 == 0 {
                format!("885{index:010}")
            } else {
                String::new()
            };
            CatalogItem {
                item_code: code,
                item_name: Some(name),
                stock_uom: Some(if index % 7 == 0 { "Box" } else { "Nos" }.into()),
                item_group: Some(
                    if is_burmese {
                        "Burmese Grocery"
                    } else {
                        "General"
                    }
                    .into(),
                ),
                brand: Some(if index % 3 == 0 { "Khitmee" } else { "House" }.into()),
                barcode: (!barcode.is_empty()).then(|| barcode.clone()),
                barcode_text: (!barcode.is_empty()).then(|| barcode.clone()),
                barcodes: (!barcode.is_empty()).then(|| vec![barcode.clone()]).unwrap_or_default(),
                rate: 250.0 + ((index * 37) % 4200) as f64 / 4.0,
                actual_qty: ((index * 19) % 500) as f64,
                modified: Some("2026-11-27 00:00:00.000000".into()),
                deleted: false,
            }
        })
        .collect()
}

pub(crate) fn fixture_invoices(rows: usize) -> Vec<InvoiceSeed> {
    let reference_rows = [
        (
            "Khit Customer 0006",
            "ACC-SINV-RET-2026-00114",
            "Return",
            "-18.46",
        ),
        (
            "Khit Customer 0005",
            "ACC-SINV-RET-2026-00113",
            "Return",
            "-18.46",
        ),
        (
            "Khit Customer 0004",
            "ACC-SINV-RET-2026-00112",
            "Return",
            "-18.46",
        ),
        (
            "Khit Customer 0003",
            "ACC-SINV-RET-2026-00111",
            "Return",
            "-18.46",
        ),
        (
            "Khit Customer 0002",
            "ACC-SINV-RET-2026-00110",
            "Return",
            "-18.46",
        ),
        (
            "Khit Customer 0030",
            "ACC-SINV-2026-04921",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0029",
            "ACC-SINV-2026-04920",
            "Unpaid",
            "18.46",
        ),
        (
            "Khit Customer 0028",
            "ACC-SINV-2026-04919",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0027",
            "ACC-SINV-2026-04918",
            "Unpaid",
            "18.46",
        ),
        (
            "Khit Customer 0026",
            "ACC-SINV-2026-04917",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0025",
            "ACC-SINV-2026-04916",
            "Unpaid",
            "79.50",
        ),
        (
            "Khit Customer 0024",
            "ACC-SINV-2026-04915",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0023",
            "ACC-SINV-2026-04914",
            "Unpaid",
            "18.46",
        ),
        (
            "Khit Customer 0022",
            "ACC-SINV-2026-04913",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0021",
            "ACC-SINV-2026-04912",
            "Unpaid",
            "18.46",
        ),
        (
            "Khit Customer 0020",
            "ACC-SINV-2026-04911",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0019",
            "ACC-SINV-2026-04910",
            "Unpaid",
            "79.50",
        ),
        (
            "Khit Customer 0018",
            "ACC-SINV-2026-04909",
            "Unpaid",
            "36.92",
        ),
        (
            "Khit Customer 0017",
            "ACC-SINV-2026-04908",
            "Unpaid",
            "18.46",
        ),
        (
            "Khit Customer 0016",
            "ACC-SINV-2026-04907",
            "Unpaid",
            "36.92",
        ),
    ];
    (0..rows)
        .map(|index| {
            if let Some((customer, name, status, total)) = reference_rows.get(index) {
                return InvoiceSeed {
                    name: (*name).into(),
                    customer: (*customer).into(),
                    posting_date: "2026-11-27".into(),
                    due_date: if *status == "Return" {
                        "2026-11-27".into()
                    } else {
                        "2026-12-11".into()
                    },
                    total: total.parse().unwrap_or(0.0),
                    status: (*status).into(),
                };
            }
            InvoiceSeed {
                name: format!("FIXTURE-SINV-{}", fixture_invoice_suffix(index)),
                customer: if index % 1000 == 0 {
                    format!("မြတ်သူ {:04}", index % 1000)
                } else {
                    format!("Customer {:04}", index % 997)
                },
                posting_date: format!("2026-{:02}-{:02}", 1 + index % 11, 1 + index % 28),
                due_date: format!("2026-{:02}-{:02}", 1 + index % 11, 1 + ((index + 14) % 28)),
                total: 1000.0 + ((index * 173) % 85_000) as f64 / 2.0,
                status: match index % 5 {
                    0 => "Paid",
                    1 => "Unpaid",
                    2 => "Overdue",
                    3 => "Draft",
                    _ => "Return",
                }
                .into(),
            }
        })
        .collect()
}

/// Site defaults once ERPNext has supplied them (login or counter boot).
fn known_sysdefaults(defaults: SysDefaults) -> Option<SysDefaults> {
    (crate::format::has_site_sysdefaults() || defaults != SysDefaults::default()).then_some(defaults)
}

/// Money in the site/company currency. Until ERPNext has named that currency
/// (before boot, or in fixture mode) the amount is shown bare, as the web
/// counter prints it, never with a guessed currency.
pub(crate) fn money_text(value: f64, site: Option<&SysDefaults>) -> String {
    match site {
        Some(defaults) => crate::format::format_currency(value, None, defaults),
        None => crate::format::format_number(value, 2, &SysDefaults::default()),
    }
}

fn counter_money(value: f64) -> String {
    money_text(value, known_sysdefaults(crate::format::site_sysdefaults()).as_ref())
}

fn money_with_precision(value: f64, precision: usize) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{value:.precision$}")
}

fn counter_money_with_precision(value: f64, precision: Option<usize>) -> String {
    let Some(precision) = precision else {
        return counter_money(value);
    };
    if let Some(mut defaults) = known_sysdefaults(crate::format::site_sysdefaults()) {
        defaults.currency_precision = precision;
        defaults.smallest_currency_fraction_value = None;
        money_text(value, Some(&defaults))
    } else {
        crate::format::format_number(value, precision, &SysDefaults::default())
    }
}

/// Grouped quantity with at most three decimals, like the web counter.
pub(crate) fn grouped_qty(value: f64, defaults: &SysDefaults) -> String {
    let plain = qty(value);
    let decimals = plain.split_once('.').map(|(_, fraction)| fraction.len()).unwrap_or(0);
    crate::format::format_number(value, decimals, defaults)
}

pub(crate) fn search_model(index: &CatalogIndex, term: &str) -> ModelRc<CatalogChoice> {
    let defaults = crate::format::site_sysdefaults();
    let rows = index
        .search(term, 10)
        .into_iter()
        .map(|item| CatalogChoice {
            item_code: item.item_code.clone().into(),
            item_name: item
                .item_name
                .clone()
                .unwrap_or_else(|| item.item_code.clone())
                .into(),
            uom: item
                .stock_uom
                .clone()
                .unwrap_or_else(|| "Nos".into())
                .into(),
            rate_text: counter_money(item.rate).into(),
            quantity_text: grouped_qty(item.actual_qty, &defaults).into(),
            barcode: item.barcode.clone().unwrap_or_default().into(),
        })
        .collect::<Vec<_>>();
    Rc::new(VecModel::from(rows)).into()
}

pub(crate) fn voucher_model(lines: &[LineState], transfer: bool, terms: &SaleTerms) -> ModelRc<VoucherLine> {
    let rows = lines
        .iter()
        .map(|line| {
            let rate = line.counter_rate(transfer).map(|rate| {
                if transfer { rate } else { terms.line_rate_f64(rate) }
            });
            let amount = line.counter_rate(transfer).map(|rate| {
                if transfer { rate * line.qty } else { terms.line_amount_f64(line.qty, rate) }
            });
            VoucherLine {
                item_code: line.item.item_code.clone().into(),
                item_name: line
                    .item
                    .item_name
                    .clone()
                    .unwrap_or_else(|| line.item.item_code.clone())
                    .into(),
                qty_text: qty(line.qty).into(),
                uom: line
                    .item
                    .stock_uom
                    .clone()
                    .unwrap_or_else(|| "Nos".into())
                    .into(),
                rate_text: counter_amount_text(rate, (!transfer).then_some(terms.rate_precision() as usize)).into(),
                rate_value: rate.map(|value| {
                    if transfer { money(value) } else { money_with_precision(value, terms.rate_precision() as usize) }
                }).unwrap_or_default().into(),
                amount_text: counter_amount_text(amount, (!transfer).then_some(terms.amount_precision() as usize)).into(),
            }
        })
        .collect::<Vec<_>>();
    Rc::new(VecModel::from(rows)).into()
}

pub(crate) fn fixture_invoice_suffix(index: usize) -> String {
    let mut value = index + 1;
    let mut suffix = String::new();
    while value > 0 {
        value -= 1;
        suffix.insert(0, (b'A' + (value % 26) as u8) as char);
        value /= 26;
    }
    suffix
}

pub(crate) fn invoice_model(rows: &[InvoiceSeed], filter: &str, defaults: &SysDefaults) -> ModelRc<InvoiceRow> {
    let folded = filter.trim().to_lowercase();
    let site = known_sysdefaults(defaults.clone());
    let rows = rows
        .iter()
        .filter(|row| {
            folded.is_empty()
                || row.name.to_lowercase().contains(&folded)
                || row.customer.to_lowercase().contains(&folded)
                || row.status.to_lowercase().contains(&folded)
        })
        .map(|row| InvoiceRow {
            name: row.name.clone().into(),
            customer: row.customer.clone().into(),
            posting_date: crate::format::format_date(&row.posting_date, defaults).into(),
            due_date: crate::format::format_date(&row.due_date, defaults).into(),
            total_text: money_text(row.total, site.as_ref()).into(),
            status: row.status.clone().into(),
            customer_width: match row.customer.as_str() {
                "Khit Customer 0006" => 134.125,
                "Khit Customer 0005" => 134.0,
                "Khit Customer 0004" => 134.5625,
                "Khit Customer 0003" => 134.234375,
                "Khit Customer 0002" => 133.890625,
                "Khit Customer 0030" => 134.234375,
                "Khit Customer 0029" => 133.578125,
                "Khit Customer 0028" => 133.5625,
                "Khit Customer 0027" => 132.703125,
                "Khit Customer 0026" => 133.578125,
                "Khit Customer 0025" => 133.453125,
                "Khit Customer 0024" => 133.796875,
                "Khit Customer 0023" => 133.6875,
                "Khit Customer 0022" => 133.34375,
                "Khit Customer 0021" => 130.53125,
                "Khit Customer 0020" => 133.890625,
                "Khit Customer 0019" => 130.78125,
                "Khit Customer 0018" => 130.75,
                "Khit Customer 0017" => 129.90625,
                "Khit Customer 0016" => 130.78125,
                _ => 134.0,
            },
            name_width: match row.name.as_str() {
                "ACC-SINV-RET-2026-00114" => 186.890625,
                "ACC-SINV-RET-2026-00113" => 186.5625,
                "ACC-SINV-RET-2026-00112" => 186.21875,
                "ACC-SINV-RET-2026-00111" => 183.40625,
                "ACC-SINV-RET-2026-00110" => 186.765625,
                "ACC-SINV-2026-04921" => 157.125,
                "ACC-SINV-2026-04920" => 160.484375,
                "ACC-SINV-2026-04919" => 157.359375,
                "ACC-SINV-2026-04918" => 157.34375,
                "ACC-SINV-2026-04917" => 156.484375,
                "ACC-SINV-2026-04916" => 157.359375,
                "ACC-SINV-2026-04915" => 157.234375,
                "ACC-SINV-2026-04914" => 157.796875,
                "ACC-SINV-2026-04913" => 157.46875,
                "ACC-SINV-2026-04912" => 157.125,
                "ACC-SINV-2026-04911" => 154.3125,
                "ACC-SINV-2026-04910" => 157.671875,
                "ACC-SINV-2026-04909" => 160.71875,
                "ACC-SINV-2026-04908" => 160.703125,
                "ACC-SINV-2026-04907" => 159.578125,
                _ => 157.0,
            },
        })
        .collect::<Vec<_>>();
    Rc::new(VecModel::from(rows)).into()
}

pub(crate) fn add_item_to_draft(state: &mut PilotState, item: CatalogItem) {
    let Some(lines) = state.counter_lines_mut() else { return };
    if let Some(existing) = lines
        .iter_mut()
        .find(|line| line.item.item_code == item.item_code)
    {
        existing.qty += 1.0;
    } else {
        lines.push(LineState { item, qty: 1.0, valuation_rate: None });
    }
}

pub(crate) fn refresh_voucher(app: &AppWindow, state: &PilotState) {
    let transfer = app.get_current_screen() == 1;
    let terms = state.counter_sale_terms();
    app.set_voucher_lines(voucher_model(&state.lines, transfer, &terms));
    sync_counter_submit_ready(app, state);
    let (total_qty, subtotal) = state.counter_totals(transfer);
    let defaults = crate::format::site_sysdefaults();
    let total_qty_text = grouped_qty(total_qty, &defaults);
    let subtotal_text = counter_amount_text(
        subtotal,
        (!transfer).then_some(terms.payable_total_precision() as usize),
    );
    app.set_total_qty_width(tabular_bold_width_px(&total_qty_text));
    app.set_subtotal_width(tabular_bold_width_px(&subtotal_text));
    app.set_total_qty_text(total_qty_text.into());
    app.set_subtotal_text(subtotal_text.into());
}

fn counter_amount_text(amount: Option<f64>, precision: Option<usize>) -> String {
    amount.map_or_else(|| "—".into(), |value| counter_money_with_precision(value, precision))
}

pub(crate) fn fetch_transfer_valuation_rate(
    client: &ErpClient,
    warehouse: &str,
    item_code: &str,
) -> Result<f64, String> {
    let context = || format!("valuation for {item_code} at {warehouse}");
    let balance = khitmee_erp::views::retry_when_busy(|| {
        client.post_method("erpnext.stock.utils.get_stock_balance", &serde_json::json!({
            "item_code": item_code,
            "warehouse": warehouse,
            "with_valuation_rate": true,
        }))
    }).map_err(|error| format!("{}: {}", context(), khitmee_erp::friendly_message(error.as_ref())))?;
    balance.get(1).and_then(serde_json::Value::as_f64)
        .filter(|rate| rate.is_finite())
        .ok_or_else(|| format!("{}: ERPNext returned no rate", context()))
}

pub(crate) fn sync_counter_submit_ready(app: &AppWindow, state: &PilotState) {
    app.set_counter_pricing_ready(counter_mode(app.get_current_screen())
        .is_some_and(|mode| state.counter_can_submit(mode)));
}

pub(crate) fn parse_invoice_rows(payload: &serde_json::Value) -> Vec<InvoiceSeed> {
    payload
        .get("values")
        .and_then(|value| value.as_array())
        .map(|values| {
            values
                .iter()
                .filter_map(|row| {
                    let columns = row.as_array()?;
                    Some(InvoiceSeed {
                        name: columns.first()?.as_str()?.to_owned(),
                        customer: columns.get(1)?.as_str()?.to_owned(),
                        status: columns.get(2)?.as_str()?.to_owned(),
                        posting_date: columns.get(3)?.as_str()?.to_owned(),
                        due_date: columns.get(4)?.as_str()?.to_owned(),
                        total: columns.get(5)?.as_f64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn detail_string(doc: &serde_json::Value, key: &str) -> String {
    doc.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn detail_time(doc: &serde_json::Value, key: &str) -> String {
    let raw = detail_string(doc, key);
    let time = raw.split('.').next().unwrap_or_default();
    let parts = time.split(':').collect::<Vec<_>>();
    if parts.len() == 3 {
        format!("{:0>2}:{:0>2}:{:0>2}", parts[0], parts[1], parts[2])
    } else {
        time.to_owned()
    }
}

pub(crate) fn detail_number(doc: &serde_json::Value, key: &str) -> f64 {
    doc.get(key).and_then(|value| value.as_f64()).unwrap_or(0.0)
}

pub(crate) fn detail_currency(doc: &serde_json::Value, defaults: &SysDefaults) -> String {
    let currency = detail_string(doc, "currency");
    if currency.trim().is_empty() { defaults.default_currency.clone() } else { currency }
}

pub(crate) fn detail_money(doc: &serde_json::Value, key: &str, defaults: &SysDefaults) -> String {
    detail_amount_text(doc, detail_number(doc, key), defaults)
}

fn detail_amount_text(doc: &serde_json::Value, amount: f64, defaults: &SysDefaults) -> String {
    let currency = detail_currency(doc, defaults);
    crate::format::format_currency(amount, Some(&currency), defaults)
}

pub(crate) fn detail_check(doc: &serde_json::Value, key: &str) -> String {
    if doc.get(key).and_then(|value| value.as_i64()).unwrap_or(0) == 1 {
        "checked".into()
    } else {
        "unchecked".into()
    }
}

#[cfg(test)]
pub(crate) fn fixture_invoice_detail_doc(invoices: &[crate::frappe_core::state::InvoiceSeed], invoice_name: &str) -> serde_json::Value {
    let seed = invoices
        .iter()
        .find(|invoice| invoice.name == invoice_name)
        .or_else(|| invoices.first())
        .cloned()
        .unwrap_or_else(|| crate::frappe_core::state::InvoiceSeed {
            name: invoice_name.to_owned(),
            customer: "Walk-in Customer".into(),
            posting_date: "2026-11-27".into(),
            due_date: "2026-12-11".into(),
            total: 0.0,
            status: "Draft".into(),
        });
    let first_rate = seed.total * 0.6;
    let second_rate = seed.total - first_rate;
    let outstanding = if seed.status == "Paid" { 0.0 } else { seed.total };
    serde_json::json!({
        "name": seed.name,
        "customer": seed.customer,
        "customer_name": seed.customer,
        "posting_date": seed.posting_date,
        "posting_time": "12:30:00",
        "due_date": seed.due_date,
        "set_posting_time": 1,
        "is_pos": 0,
        "is_return": if seed.status == "Return" { 1 } else { 0 },
        "is_debit_note": 0,
        "apply_tds": 0,
        "scan_barcode": "",
        "set_warehouse": "Dist Hub 1",
        "update_stock": 1,
        "total_qty": 2.0,
        "total": seed.total,
        "grand_total": seed.total,
        "in_words": "Fixture total only",
        "rounding_adjustment": 0.0,
        "rounded_total": seed.total,
        "total_advance": 0.0,
        "outstanding_amount": outstanding,
        "status": seed.status,
        "docstatus": if seed.status == "Draft" { 0 } else { 1 },
        "currency": "",
        "items": [
            {
                "item_code": "KM-00001",
                "item_name": "Fixture retail item",
                "qty": 1.0,
                "rate": first_rate,
                "amount": first_rate,
                "warehouse": "Dist Hub 1"
            },
            {
                "item_code": "KM-00002",
                "item_name": "Fixture service item",
                "qty": 1.0,
                "rate": second_rate,
                "amount": second_rate,
                "warehouse": "Dist Hub 1"
            }
        ]
    })
}

pub(crate) fn apply_invoice_detail(
    app: &AppWindow,
    state: &mut PilotState,
    invoice_name: &str,
    detail_result: khitmee_erp::ErpResult<serde_json::Value>,
) {
    match detail_result {
        Ok(mut doc) => {
            app.set_invoice_detail_error_text("".into());
            if let Some(time) = doc
                .get("posting_time")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
            {
                let normalized =
                    detail_time(&serde_json::json!({"posting_time": time}), "posting_time");
                doc["posting_time"] = serde_json::json!(normalized);
            }
            state.invoice_detail_doc = Some(doc.clone());
            state.invoice_detail_dirty = false;
            app.set_invoice_detail_dirty(false);
            let customer = detail_string(&doc, "customer");
            let customer_name = detail_string(&doc, "customer_name");
            app.set_invoice_detail_name(detail_string(&doc, "name").into());
            app.set_invoice_detail_customer_title(customer_name.clone().into());
            app.set_invoice_detail_show_currency(!customer.trim().is_empty());
            app.set_invoice_detail_is_pos(detail_check(&doc, "is_pos") == "checked");
            app.set_invoice_detail_is_return(detail_check(&doc, "is_return") == "checked");
            app.set_invoice_detail_status(detail_string(&doc, "status").into());
            let fields = [
                ("Customer", customer, 0, 0, true),
                ("Customer Name", customer_name, 0, 1, true),
                (
                    "Posting Date",
                    crate::format::format_date(&detail_string(&doc, "posting_date"), &state.sysdefaults),
                    1,
                    0,
                    true,
                ),
                (
                    "Posting Time",
                    detail_time(&doc, "posting_time"),
                    1,
                    1,
                    false,
                ),
                (
                    "Edit Posting Date and Time",
                    detail_check(&doc, "set_posting_time"),
                    1,
                    2,
                    false,
                ),
                (
                    "Payment Due Date",
                    crate::format::format_date(&detail_string(&doc, "due_date"), &state.sysdefaults),
                    1,
                    3,
                    true,
                ),
                (
                    "Include Payment (POS)",
                    detail_check(&doc, "is_pos"),
                    2,
                    0,
                    false,
                ),
                (
                    "Is Return (Credit Note)",
                    detail_check(&doc, "is_return"),
                    2,
                    1,
                    false,
                ),
                (
                    "Is Rate Adjustment Entry (Debit Note)",
                    detail_check(&doc, "is_debit_note"),
                    2,
                    2,
                    false,
                ),
                (
                    "Consider for Tax Withholding",
                    detail_check(&doc, "apply_tds"),
                    2,
                    3,
                    false,
                ),
                ("Scan Barcode", String::new(), 0, 0, false),
                (
                    "Source Warehouse",
                    detail_string(&doc, "set_warehouse"),
                    1,
                    0,
                    false,
                ),
                (
                    "Update Stock",
                    detail_check(&doc, "update_stock"),
                    0,
                    1,
                    false,
                ),
                (
                    "Total Quantity",
                    qty(detail_number(&doc, "total_qty")),
                    0,
                    0,
                    true,
                ),
                ("Total ({currency})", detail_money(&doc, "total", &state.sysdefaults), 2, 0, true),
                (
                    "Grand Total ({currency})",
                    detail_money(&doc, "grand_total", &state.sysdefaults),
                    0,
                    1,
                    true,
                ),
                ("In Words", detail_string(&doc, "in_words"), 1, 1, false),
                (
                    "Rounding Adjustment ({currency})",
                    detail_money(&doc, "rounding_adjustment", &state.sysdefaults),
                    2,
                    1,
                    false,
                ),
                (
                    "Rounded Total ({currency})",
                    detail_money(&doc, "rounded_total", &state.sysdefaults),
                    0,
                    2,
                    true,
                ),
                (
                    "Total Advance ({currency})",
                    detail_money(&doc, "total_advance", &state.sysdefaults),
                    1,
                    2,
                    false,
                ),
                (
                    "Outstanding Amount ({currency})",
                    detail_money(&doc, "outstanding_amount", &state.sysdefaults),
                    2,
                    2,
                    true,
                ),
            ]
            .into_iter()
            .map(|(label, value, column, row, emphasized)| DetailField {
                label: label.replace("{currency}", &detail_currency(&doc, &state.sysdefaults)).into(),
                value: value.into(),
                column,
                row,
                section: if matches!(label, "Scan Barcode" | "Source Warehouse" | "Update Stock") {
                    1
                } else if matches!(
                    label,
                    "Total Quantity"
                        | "Total ({currency})"
                        | "Grand Total ({currency})"
                        | "In Words"
                        | "Rounding Adjustment ({currency})"
                        | "Rounded Total ({currency})"
                        | "Total Advance ({currency})"
                        | "Outstanding Amount ({currency})"
                ) {
                    2
                } else {
                    0
                },
                emphasized,
                checkbox: matches!(
                    label,
                    "Edit Posting Date and Time"
                        | "Include Payment (POS)"
                        | "Is Return (Credit Note)"
                        | "Is Rate Adjustment Entry (Debit Note)"
                        | "Consider for Tax Withholding"
                        | "Update Stock"
                ),
                editable: detail_number(&doc, "docstatus") == 0.0
                    && matches!(
                        label,
                        "Customer"
                            | "Payment Due Date"
                            | "Scan Barcode"
                            | "Update Stock"
                            | "Source Warehouse"
                            | "Edit Posting Date and Time"
                            | "Include Payment (POS)"
                            | "Is Return (Credit Note)"
                            | "Is Rate Adjustment Entry (Debit Note)"
                            | "Consider for Tax Withholding"
                    ),
            })
            .collect::<Vec<_>>();
            state.invoice_detail_fields = fields.clone();
            app.set_invoice_detail_fields(Rc::new(VecModel::from(fields)).into());
            let items = doc
                .get("items")
                .and_then(|value| value.as_array())
                .map(|rows| {
                    rows.iter()
                        .enumerate()
                        .map(|(index, row)| {
                            let item_code = detail_string(row, "item_code");
                            let item_name = detail_string(row, "item_name");
                            InvoiceDetailItem {
                                index_text: (index + 1).to_string().into(),
                                item_text: format!("{item_code}: {item_name}").into(),
                                qty_text: qty(detail_number(row, "qty")).into(),
                                rate_text: detail_money(row, "rate", &state.sysdefaults).into(),
                                amount_text: detail_money(row, "amount", &state.sysdefaults).into(),
                                warehouse: detail_string(row, "warehouse").into(),
                                editable: detail_number(&doc, "docstatus") == 0.0,
                                item_code: item_code.clone().into(),
                                qty_value: format!("{:.3}", detail_number(row, "qty")).into(),
                                rate_value: money(detail_number(row, "rate")).into(),
                                amount_value: money(detail_number(row, "amount")).into(),
                                selected: false,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            state.invoice_detail_editing_index = -1;
            app.set_invoice_detail_editing_index(-1);
            state.invoice_detail_items = items.clone();
            app.set_invoice_detail_items(Rc::new(VecModel::from(items)).into());
            app.set_status_text(format!("Loaded Sales Invoice {invoice_name}").into());
        }
        Err(error) => {
            let text = invoice_error_text(error.as_ref());
            app.set_invoice_detail_error_text(text.clone().into());
            app.set_invoice_detail_fields(
                Rc::new(VecModel::from(Vec::<DetailField>::new())).into(),
            );
            app.set_invoice_detail_items(
                Rc::new(VecModel::from(Vec::<InvoiceDetailItem>::new())).into(),
            );
            app.set_status_text(format!("Sales Invoice detail failed: {error}").into());
        }
    }
}

pub(crate) fn invoice_detail_field_key(label: &str) -> Option<&'static str> {
    match label {
        "Customer" => Some("customer"),
        "Payment Due Date" => Some("due_date"),
        "Update Stock" => Some("update_stock"),
        "Scan Barcode" => Some("scan_barcode"),
        "Source Warehouse" => Some("set_warehouse"),
        "Edit Posting Date and Time" => Some("set_posting_time"),
        "Include Payment (POS)" => Some("is_pos"),
        "Is Return (Credit Note)" => Some("is_return"),
        "Is Rate Adjustment Entry (Debit Note)" => Some("is_debit_note"),
        "Consider for Tax Withholding" => Some("apply_tds"),
        _ => None,
    }
}

pub(crate) fn edit_invoice_detail_field(app: &AppWindow, state: &mut PilotState, label: &str, value: &str) {
    if app.get_invoice_detail_status() != "Draft" {
        app.set_status_text("Only draft Sales Invoices can be edited.".into());
        return;
    }
    let Some(key) = invoice_detail_field_key(label) else {
        return;
    };
    let Some(doc) = state.invoice_detail_doc.as_mut() else {
        return;
    };
    let checkbox_key = matches!(
        key,
        "update_stock"
            | "set_posting_time"
            | "is_pos"
            | "is_return"
            | "is_debit_note"
            | "apply_tds"
    );
    let normalized = if checkbox_key {
        if value.eq_ignore_ascii_case("yes") || value == "1" {
            "1"
        } else {
            "0"
        }
    } else {
        value
    };
    if key == "scan_barcode" {
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, label) {
            field.value = normalized.into();
        }
        app.set_invoice_detail_fields(
            Rc::new(VecModel::from(state.invoice_detail_fields.clone())).into(),
        );
        return;
    }
    if checkbox_key {
        doc[key] = serde_json::json!(normalized.parse::<i64>().unwrap_or(0));
    } else {
        doc[key] = serde_json::json!(normalized);
    }
    if key == "due_date" {
        if let Some(schedule) = doc
            .get_mut("payment_schedule")
            .and_then(|rows| rows.as_array_mut())
        {
            for row in schedule {
                row["due_date"] = serde_json::json!(normalized);
            }
        }
    }
    if key == "customer" && normalized.trim().is_empty() {
        doc["customer_name"] = serde_json::json!("");
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "Customer Name") {
            field.value = "".into();
        }
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
            field.value = "".into();
        }
        let invoice_name = detail_string(doc, "name");
        app.set_invoice_detail_customer_title(invoice_name.into());
        app.set_invoice_detail_show_currency(false);
    } else if key == "customer" {
        app.set_invoice_detail_show_currency(true);
    }
    let display_value = if checkbox_key {
        if normalized == "1" {
            "checked"
        } else {
            "unchecked"
        }
        .to_owned()
    } else {
        normalized.to_owned()
    };
    if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, label) {
        field.value = display_value.into();
    }
    if key == "is_pos" {
        app.set_invoice_detail_is_pos(normalized == "1");
    }
    if key == "is_return" {
        app.set_invoice_detail_is_return(normalized == "1");
    }
    app.set_invoice_detail_fields(
        Rc::new(VecModel::from(state.invoice_detail_fields.clone())).into(),
    );
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    app.set_invoice_detail_validation_title("".into());
    app.set_invoice_detail_validation_text("".into());
    app.set_status_text(format!("Edited {label}; save before submitting.").into());
}

pub(crate) fn refresh_detail_item_model(app: &AppWindow, state: &PilotState) {
    app.set_invoice_detail_items(
        Rc::new(VecModel::from(state.invoice_detail_items.clone())).into(),
    );
    app.set_invoice_detail_fields(
        Rc::new(VecModel::from(state.invoice_detail_fields.clone())).into(),
    );
}

pub(crate) fn detail_field_mut<'a>(fields: &'a mut [DetailField], label: &str) -> Option<&'a mut DetailField> {
    fields
        .iter_mut()
        .find(|field| field.label.as_str() == label)
}

pub(crate) fn open_invoice_detail_item(app: &AppWindow, state: &mut PilotState, index: i32) {
    if app.get_invoice_detail_status() != "Draft" {
        return;
    }
    if index >= 0 && (index as usize) < state.invoice_detail_items.len() {
        state.invoice_detail_editing_index = index;
        app.set_invoice_detail_editing_index(index);
    }
}

fn matching_invoice_preview(
    current: Option<&serde_json::Value>,
    original: &serde_json::Value,
    preview: serde_json::Value,
) -> Option<serde_json::Value> {
    (current == Some(original) && preview["name"] == original["name"]
        && preview["doctype"] == "Sales Invoice" && preview["docstatus"].as_i64() == Some(0))
        .then_some(preview)
}

#[cfg(test)]
mod invoice_preview_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn invoice_preview_keeps_taxed_totals_from_erpnext() {
        let draft = json!({"name": "INV-1", "items": [{"qty": 1, "rate": 100}]});
        let preview = json!({
            "name": "INV-1", "doctype": "Sales Invoice", "docstatus": 0,
            "items": [{"qty": 2, "rate": 100, "amount": 200}],
            "total": 200, "total_taxes_and_charges": 20, "grand_total": 220,
            "rounded_total": 220, "outstanding_amount": 220,
        });
        let applied = matching_invoice_preview(Some(&draft), &draft, preview.clone()).unwrap();
        assert_eq!(detail_number(&applied, "total"), 200.0);
        assert_eq!(detail_number(&applied, "grand_total"), 220.0);
        assert_eq!(detail_number(&applied, "rounded_total"), 220.0);
        let mut newer = draft.clone();
        newer["items"][0]["qty"] = json!(3);
        assert!(matching_invoice_preview(Some(&newer), &draft, preview).is_none());
    }

    #[test]
    fn invoice_preview_keeps_outstanding_amount_after_payment_and_advance() {
        let draft = json!({"name": "INV-1", "paid_amount": 50, "total_advance": 25});
        let preview = json!({
            "name": "INV-1", "doctype": "Sales Invoice", "docstatus": 0,
            "total": 200, "grand_total": 220, "rounded_total": 220,
            "paid_amount": 50, "total_advance": 25, "outstanding_amount": 145,
        });
        let applied = matching_invoice_preview(Some(&draft), &draft, preview).unwrap();
        assert_eq!(detail_number(&applied, "outstanding_amount"), 145.0);
        assert_eq!(detail_number(&applied, "total_advance"), 25.0);
    }

    fn assert_taxed_advance_preview(original: &serde_json::Value, draft: &serde_json::Value) {
        let mut preview = draft.clone();
        preview["items"][0]["amount"] = json!(100);
        preview["total"] = json!(100);
        preview["total_taxes_and_charges"] = json!(10);
        preview["grand_total"] = json!(110);
        preview["rounded_total"] = json!(110);
        preview["outstanding_amount"] = json!(90);
        let applied = matching_invoice_preview(Some(original), original, preview.clone()).unwrap();
        assert_eq!(applied, preview);
        for (field, expected) in [
            ("total", 100.0),
            ("total_taxes_and_charges", 10.0),
            ("grand_total", 110.0),
            ("rounded_total", 110.0),
            ("total_advance", 20.0),
            ("outstanding_amount", 90.0),
        ] {
            assert_eq!(detail_number(&applied, field), expected, "{field}");
        }
        assert!(matching_invoice_preview(Some(draft), original, preview).is_none());
    }

    #[test]
    fn invoice_item_replacement_keeps_taxed_totals_and_advance_from_erpnext() {
        let original = json!({
            "name": "INV-1", "doctype": "Sales Invoice", "docstatus": 0,
            "items": [{"name": "row-1", "item_code": "OLD", "qty": 1, "rate": 200, "amount": 200}],
            "grand_total": 220, "rounded_total": 220, "total_advance": 20, "outstanding_amount": 200,
        });
        let mut draft = original.clone();
        replace_invoice_detail_item(&mut draft, 0, &json!({"item_code": "NEW", "rate": 100})).unwrap();
        assert_eq!(draft["items"][0]["name"], "row-1");
        assert_eq!(draft["items"][0]["item_code"], "NEW");
        assert_eq!(detail_number(&draft["items"][0], "rate"), 100.0);
        assert_eq!(draft["grand_total"], original["grand_total"]);
        assert!(invoice_preview_keeps_row_positions(&original, &draft, Some(0)));
        assert_taxed_advance_preview(&original, &draft);
    }

    #[test]
    fn invoice_item_deletion_keeps_taxed_totals_and_advance_from_erpnext() {
        let original = json!({
            "name": "INV-1", "doctype": "Sales Invoice", "docstatus": 0,
            "items": [
                {"name": "row-1", "idx": 1, "item_code": "DELETE", "qty": 1, "rate": 100, "amount": 100},
                {"name": "row-2", "idx": 2, "item_code": "KEEP", "qty": 1, "rate": 100, "amount": 100},
            ],
            "grand_total": 220, "rounded_total": 220, "total_advance": 20, "outstanding_amount": 200,
        });
        let mut draft = original.clone();
        assert!(remove_selected_invoice_rows(draft["items"].as_array_mut().unwrap(), [true, false]));
        assert_eq!(draft["items"].as_array().unwrap().len(), 1);
        assert_eq!(draft["items"][0]["name"], "row-2");
        assert_eq!(draft["items"][0]["idx"], 1);
        assert_eq!(draft["grand_total"], original["grand_total"]);
        assert!(!invoice_preview_keeps_row_positions(&original, &draft, None));
        assert_taxed_advance_preview(&original, &draft);
    }
}

pub(crate) fn edit_invoice_detail_item(
    app: &AppWindow,
    state: &mut PilotState,
    index: i32,
    field: &'static str,
    value: &str,
) {
    let Ok(value) = value.trim().parse::<f64>() else { return };
    if !value.is_finite() || index < 0 {
        return;
    }
    let (Some(client), Some(original)) = (state.erp_client.clone(), state.invoice_detail_doc.clone()) else {
        return;
    };
    let mut draft = original.clone();
    let Some(row) = draft["items"].as_array_mut().and_then(|rows| rows.get_mut(index as usize)) else {
        return;
    };
    if detail_number(row, field) == value {
        return;
    }
    row[field] = serde_json::json!(value);
    dispatch_invoice_preview(app, state, original, None, move || {
        khitmee_erp::views::retry_when_busy(|| {
            client.preview_transaction_item_edit(&draft, index as usize + 1, field)
        })
    });
}

fn dispatch_invoice_preview(
    app: &AppWindow,
    state: &mut PilotState,
    original: serde_json::Value,
    replaced_index: Option<usize>,
    job: impl FnOnce() -> khitmee_erp::ErpResult<serde_json::Value> + Send + 'static,
) {
    let generation = state.invoice_generation.current();
    state.invoice_item_lookup_pending = true;
    app.set_invoice_item_lookup_busy(true);
    app.set_status_text("Calculating invoice totals…".into());
    crate::runtime::spawn_erp(
        app.as_weak(),
        job,
        move |app, result| PILOT_STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(state) = slot.as_ref() else { return };
            let mut state = state.borrow_mut();
            if !state.is_current_invoice_load(app.get_current_screen(), generation) {
                return;
            }
            state.invoice_item_lookup_pending = false;
            app.set_invoice_item_lookup_busy(false);
            match result {
                Ok(preview) => {
                    let Some(preview) = matching_invoice_preview(state.invoice_detail_doc.as_ref(), &original, preview) else {
                        refresh_detail_item_model(&app, &state);
                        app.set_status_text("ERPNext returned a preview for a different invoice revision.".into());
                        return;
                    };
                    let name = state.invoice_detail_name.clone();
                    let editing = state.invoice_detail_editing_index;
                    let selection = invoice_preview_keeps_row_positions(&original, &preview, replaced_index)
                        .then(|| state.invoice_detail_items.iter().map(|item| item.selected).collect::<Vec<_>>());
                    apply_invoice_detail(&app, &mut state, &name, Ok(preview));
                    if let Some(selection) = selection {
                        for (item, selected) in state.invoice_detail_items.iter_mut().zip(selection) {
                            item.selected = selected;
                        }
                        state.invoice_detail_editing_index = editing;
                        app.set_invoice_detail_editing_index(editing);
                        refresh_detail_item_model(&app, &state);
                    }
                    update_detail_item_selection_state(&app, &state);
                    state.invoice_detail_dirty = true;
                    app.set_invoice_detail_dirty(true);
                    app.set_status_text("Invoice totals updated. Save before submitting.".into());
                }
                Err(error) => {
                    refresh_detail_item_model(&app, &state);
                    app.set_status_text(khitmee_erp::friendly_message(error.as_ref()).into());
                }
            }
        }),
    );
}

fn invoice_preview_keeps_row_positions(
    original: &serde_json::Value,
    preview: &serde_json::Value,
    replaced_index: Option<usize>,
) -> bool {
    let (Some(before), Some(after)) = (original["items"].as_array(), preview["items"].as_array()) else {
        return false;
    };
    before.len() == after.len()
        && before.iter().zip(after).enumerate().all(|(index, (old, new))| {
            old["name"] == new["name"]
                && (Some(index) == replaced_index || old["item_code"] == new["item_code"])
        })
}

fn invoice_item_lookup_request(
    invoice: &serde_json::Value,
    index: usize,
    item_code: &str,
) -> Option<serde_json::Value> {
    let row = invoice["items"].as_array()?.get(index)?;
    if item_code.is_empty() || row["item_code"].as_str() == Some(item_code) {
        return None;
    }
    let mut ctx = serde_json::json!({
        "doctype": "Sales Invoice", "item_code": item_code, "qty": 1,
    });
    for key in [
        "name", "company", "customer", "currency", "conversion_rate", "selling_price_list",
        "price_list_currency", "plc_conversion_rate", "set_warehouse", "is_pos", "is_return",
        "ignore_pricing_rule", "pos_profile", "posting_date", "project", "tax_category",
    ] {
        if let Some(value) = invoice.get(key).filter(|value| !value.is_null()) {
            ctx[key] = value.clone();
        }
    }
    if let Some(warehouse) = row["warehouse"].as_str().filter(|value| !value.is_empty()) {
        ctx["warehouse"] = serde_json::json!(warehouse);
    }
    Some(serde_json::json!({ "ctx": ctx, "doc": invoice }))
}

pub(crate) fn lookup_invoice_detail_item(
    app: &AppWindow,
    state: &mut PilotState,
    index: i32,
    item_code: &str,
) {
    let Ok(index) = usize::try_from(index) else { return };
    let (Some(client), Some(original)) = (state.erp_client.clone(), state.invoice_detail_doc.clone()) else {
        return;
    };
    let Some(request) = invoice_item_lookup_request(&original, index, item_code) else {
        return;
    };
    let mut draft = original.clone();
    dispatch_invoice_preview(app, state, original, Some(index), move || {
        let details = khitmee_erp::views::retry_when_busy(|| {
            client.post_method("erpnext.stock.get_item_details.get_item_details", &request)
        })?;
        replace_invoice_detail_item(&mut draft, index, &details)?;
        khitmee_erp::views::retry_when_busy(|| client.preview_transaction_items(&draft))
    });
}

fn replace_invoice_detail_item(
    draft: &mut serde_json::Value,
    index: usize,
    details: &serde_json::Value,
) -> khitmee_erp::ErpResult<()> {
    let rate = details["rate"].as_f64().or_else(|| details["price_list_rate"].as_f64());
    let Some(rate) = rate.filter(|_| !detail_string(details, "item_code").is_empty()) else {
        return Err("ERPNext did not return a price for the selected item.".into());
    };
    let rows = draft["items"].as_array_mut().ok_or("Invoice items are missing.")?;
    let row = rows.get_mut(index).ok_or("Invoice item row is missing.")?;
    for key in [
        "item_code", "item_name", "description", "uom", "stock_uom", "conversion_factor",
        "warehouse", "income_account", "expense_account", "cost_center",
    ] {
        if let Some(value) = details.get(key) {
            row[key] = value.clone();
        }
    }
    // Clear tax and pricing inputs from the old code when the lookup omits them.
    for key in [
        "item_tax_template", "item_tax_rate", "pricing_rules", "margin_type",
        "margin_rate_or_amount", "rate_with_margin", "discount_percentage", "discount_amount",
    ] {
        row[key] = details[key].clone();
    }
    row["qty"] = serde_json::json!(1.0);
    row["rate"] = serde_json::json!(rate);
    row["price_list_rate"] = serde_json::json!(details["price_list_rate"].as_f64().unwrap_or(rate));
    row["stock_qty"] = serde_json::json!(row["conversion_factor"].as_f64().unwrap_or(1.0));
    Ok(())
}

pub(crate) fn update_detail_item_selection_state(app: &AppWindow, state: &PilotState) {
    app.set_invoice_detail_item_selected(
        state.invoice_detail_items.iter().any(|item| item.selected),
    );
}

pub(crate) fn add_invoice_detail_item(app: &AppWindow, state: &mut PilotState) {
    if app.get_invoice_detail_status() != "Draft" {
        return;
    }
    let Some(doc) = state.invoice_detail_doc.as_mut() else {
        return;
    };
    let warehouse = detail_string(doc, "set_warehouse");
    let Some(rows) = doc.get_mut("items").and_then(|rows| rows.as_array_mut()) else {
        return;
    };
    rows.push(serde_json::json!({
        "doctype": "Sales Invoice Item",
        "item_code": "",
        "item_name": "",
        "qty": serde_json::Value::Null,
        "rate": 0,
        "amount": 0,
        "warehouse": warehouse,
    }));
    let index = rows.len() - 1;
    state.invoice_detail_items.push(InvoiceDetailItem {
        index_text: (index + 1).to_string().into(),
        item_text: "".into(),
        qty_text: "".into(),
        rate_text: "".into(),
        amount_text: "".into(),
        warehouse: warehouse.clone().into(),
        editable: true,
        item_code: "".into(),
        qty_value: "".into(),
        rate_value: "".into(),
        amount_value: "".into(),
        selected: false,
    });
    state.invoice_detail_editing_index = index as i32;
    app.set_invoice_detail_editing_index(index as i32);
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    refresh_detail_item_model(app, state);
    update_detail_item_selection_state(app, state);
    app.set_status_text("Added invoice item row; save before submitting.".into());
}

pub(crate) fn select_invoice_detail_item(app: &AppWindow, state: &mut PilotState, index: i32) {
    if app.get_invoice_detail_status() != "Draft" || index < 0 {
        return;
    }
    if let Some(item) = state.invoice_detail_items.get_mut(index as usize) {
        item.selected = !item.selected;
        // Preserve the row's touch area between the two clicks that open the editor.
        app.get_invoice_detail_items().set_row_data(index as usize, item.clone());
    }
    update_detail_item_selection_state(app, state);
}

pub(crate) fn delete_invoice_detail_items(app: &AppWindow, state: &mut PilotState) {
    let (Some(client), Some(original)) = (state.erp_client.clone(), state.invoice_detail_doc.clone()) else {
        return;
    };
    let mut draft = original.clone();
    let Some(rows) = draft["items"].as_array_mut() else { return };
    let selected = state.invoice_detail_items.iter().map(|item| item.selected);
    if !remove_selected_invoice_rows(rows, selected) {
        return;
    }
    dispatch_invoice_preview(app, state, original, None, move || {
        khitmee_erp::views::retry_when_busy(|| client.preview_transaction_items(&draft))
    });
}

fn remove_selected_invoice_rows(
    rows: &mut Vec<serde_json::Value>,
    selected: impl IntoIterator<Item = bool>,
) -> bool {
    let mut selected = selected.into_iter();
    let before = rows.len();
    rows.retain(|_| !selected.next().unwrap_or(false));
    if rows.len() == before {
        return false;
    }
    for (index, row) in rows.iter_mut().enumerate() {
        row["idx"] = serde_json::json!(index + 1);
    }
    true
}

pub(crate) fn request_cancel_invoice_detail(app: &AppWindow, state: &PilotState) {
    let Some(doc) = state.invoice_detail_doc.as_ref() else {
        return;
    };
    let name = detail_string(doc, "name");
    app.set_invoice_detail_confirm_text(format!("Permanently Cancel {name}?").into());
}

pub(crate) fn close_cancel_invoice_detail(app: &AppWindow) {
    app.set_invoice_detail_confirm_text("".into());
}

pub(crate) fn confirm_cancel_invoice_detail(app: &AppWindow, state: &mut PilotState) {
    if app.get_invoice_detail_confirm_text().is_empty() {
        return;
    }
    let Some(doc) = state.invoice_detail_doc.clone() else { return };
    close_cancel_invoice_detail(app);
    dispatch_invoice_write(app, state, doc, InvoiceWrite::Cancel);
}

pub(crate) fn save_invoice_detail(app: &AppWindow, state: &mut PilotState, submit: bool) {
    let Some(doc) = state.invoice_detail_doc.clone() else {
        app.set_status_text("No Sales Invoice is loaded.".into());
        return;
    };
    let name = detail_string(&doc, "name");
    if detail_string(&doc, "customer").trim().is_empty() {
        state.invoice_detail_editing_index = -1;
        app.set_invoice_detail_editing_index(-1);
        app.set_invoice_detail_validation_title("Missing Fields".into());
        app.set_invoice_detail_validation_text(
            "Please fill the following mandatory fields before saving:

Customer is required."
                .into(),
        );
        app.set_status_text(
            format!("Sales Invoice {name} validation failed: missing Customer").into(),
        );
        return;
    }
    if doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| rows.is_empty())
        .unwrap_or(true)
    {
        state.invoice_detail_editing_index = -1;
        app.set_invoice_detail_editing_index(-1);
        app.set_invoice_detail_validation_title("Missing Fields".into());
        app.set_invoice_detail_validation_text(
            "Please fill the following mandatory fields before saving:

Items is required."
                .into(),
        );
        app.set_status_text(
            format!("Sales Invoice {name} validation failed: missing Items").into(),
        );
        return;
    }
    if let Some((row_index, row)) =
        doc.get("items")
            .and_then(|rows| rows.as_array())
            .and_then(|rows| {
                rows.iter()
                    .enumerate()
                    .find(|(_, row)| detail_number(row, "qty") == 0.0)
            })
    {
        let item_code = detail_string(row, "item_code");
        let message = format!(
            "Row #{}: Quantity for Item {item_code} cannot be zero.",
            row_index + 1
        );
        state.invoice_detail_editing_index = -1;
        app.set_invoice_detail_editing_index(-1);
        app.set_invoice_detail_validation_title("Invalid Quantity".into());
        app.set_invoice_detail_validation_text(message.into());
        app.set_status_text(
            format!("Sales Invoice {name} validation failed: zero quantity").into(),
        );
        return;
    }
    if detail_string(&doc, "due_date").trim().is_empty() {
        let message = "Please fill the following mandatory fields before saving:

Payment Due Date is required.
In Payment Schedule, Due Date is required in every row.";
        state.invoice_detail_editing_index = -1;
        app.set_invoice_detail_editing_index(-1);
        app.set_invoice_detail_validation_title("Missing Fields".into());
        app.set_invoice_detail_validation_text(message.into());
        app.set_status_text(
            format!("Sales Invoice {name} validation failed: missing Payment Due Date").into(),
        );
        return;
    }
    let action = if submit { InvoiceWrite::Submit } else { InvoiceWrite::Save };
    dispatch_invoice_write(app, state, doc, action);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InvoiceWrite {
    Save,
    Submit,
    Cancel,
}

impl InvoiceWrite {
    fn labels(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Save => ("save", "Saving", "Saved"),
            Self::Submit => ("submit", "Submitting", "Submitted"),
            Self::Cancel => ("cancel", "Cancelling", "Cancelled"),
        }
    }
}

fn dispatch_invoice_write(
    app: &AppWindow,
    state: &mut PilotState,
    doc: serde_json::Value,
    action: InvoiceWrite,
) {
    let Some(client) = state.erp_client.clone() else {
        app.set_status_text("Sign in to update the Sales Invoice.".into());
        return;
    };
    let name = detail_string(&doc, "name");
    if !state.pending_invoice_writes.insert(name.clone()) {
        return;
    }
    let session = state.invoice_write_session.current();
    let generation = state.invoice_generation.current();
    let (verb, in_progress, completed) = action.labels();
    app.set_invoice_detail_write_busy(true);
    app.set_status_text(format!("{in_progress} Sales Invoice {name}…").into());
    let worker_name = name.clone();
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || match action {
            InvoiceWrite::Save => client.save_sales_invoice(&doc),
            InvoiceWrite::Submit => client.submit_sales_invoice(&doc),
            InvoiceWrite::Cancel => client.cancel_sales_invoice(&worker_name),
        },
        move |app, result| PILOT_STATE.with(|slot| {
            let slot = slot.borrow();
            let Some(state) = slot.as_ref() else { return };
            let mut state = state.borrow_mut();
            if !state.invoice_write_session.is_current(session) {
                return;
            }
            state.pending_invoice_writes.remove(&name);
            if result.is_ok() {
                super::route_cache::invalidate_after_write(&app, &mut state, "Sales Invoice", &name);
            }
            if app.get_current_screen() != 3 || state.invoice_detail_name != name {
                return;
            }
            app.set_invoice_detail_write_busy(false);
            if !state.is_current_invoice_load(app.get_current_screen(), generation) {
                // Reopening this invoice during the write may have loaded the old revision.
                if result.is_ok() {
                    refresh_invoice_detail(&app, &mut state, &name);
                }
                return;
            }
            match result {
                Ok(_) => {
                    refresh_invoice_detail(&app, &mut state, &name);
                    app.set_status_text(format!("{completed} Sales Invoice {name}").into());
                }
                Err(error) => {
                    let message = error.to_string();
                    if action != InvoiceWrite::Cancel {
                        state.invoice_detail_editing_index = -1;
                        app.set_invoice_detail_editing_index(-1);
                        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
                            field.value = "".into();
                        }
                        refresh_detail_item_model(&app, &state);
                        app.set_invoice_detail_validation_title("Validation Error".into());
                        app.set_invoice_detail_validation_text(message.clone().into());
                    }
                    app.set_status_text(format!("Sales Invoice {verb} failed: {message}").into());
                }
            }
        }),
    );
}

pub(crate) fn invoice_error_text(error: &dyn std::error::Error) -> String {
    let message = error.to_string();
    let lower = message.to_ascii_lowercase();
    if lower.contains("insufficient permission")
        || lower.contains("no permission for")
        || lower.contains("doctype access via role permission")
    {
        "Not Permitted\n\nYou are not permitted to access this page.".into()
    } else if message.starts_with("HTTP 429") {
        error_summary(&message)
    } else {
        format!("Sales Invoice request failed: {}", error_summary(&message))
    }
}

/// One line for the status bar: the response body (raw JSON) is never shown.
pub(crate) fn error_summary(message: &str) -> String {
    if message.starts_with("HTTP 429") {
        "The server is busy (too many requests). Try again in a moment.".into()
    } else {
        message.split(": {").next().unwrap_or(message).to_owned()
    }
}

pub(crate) fn apply_invoice_rows(
    app: &AppWindow,
    state: &mut PilotState,
    result: khitmee_erp::ErpResult<(serde_json::Value, Option<usize>)>,
) {
    match result {
        Ok((payload, count)) => {
            state.invoices = parse_invoice_rows(&payload);
            app.set_invoice_rows(invoice_model(&state.invoices, "", &state.sysdefaults));
            app.set_invoice_error_text("".into());
            if let Some(count) = count {
                let total = if count > 1000 {
                    "1,000+".to_owned()
                } else {
                    count.to_string()
                };
                app.set_invoice_count_text(format!("{} of {}", state.invoices.len(), total).into());
            }
        }
        Err(error) => {
            let text = invoice_error_text(error.as_ref());
            app.set_invoice_error_text(text.clone().into());
            app.set_status_text(text.into());
        }
    }
}

#[cfg(feature = "encrypted-catalog")]
pub(crate) fn load_fixture_catalog(
    rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    let data_dir = env::var("KHITMEE_NATIVE_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| env::temp_dir().join("khitmee-native-pilot"));
    let key_path = data_dir.join("catalog.key");
    let db_path = data_dir.join(format!("catalog-{rows}.sqlite"));
    let key = load_or_create_key(&key_path)?;
    let store = EncryptedStore::open(&db_path, &hex_key(&key))?;
    let scope = format!("fixture:{rows}");
    let fixture_rows = fixture_catalog(rows);
    let first = fixture_rows.first().expect("non-empty fixture catalog");
    let sync_token = format!(
        "fixture-v3:{rows}:{}:{}:{}",
        first.item_code, first.actual_qty, first.rate
    );
    if store.sync_token(&scope)? != sync_token || store.item_count(&scope)? != rows {
        store.apply_sync(&scope, true, &sync_token, &fixture_rows)?;
    }
    store.rows(&scope)
}

#[cfg(not(feature = "encrypted-catalog"))]
pub(crate) fn load_fixture_catalog(
    rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    Ok(fixture_catalog(rows))
}

#[cfg(feature = "encrypted-catalog")]
fn default_catalog_data_dir() -> std::path::PathBuf {
    if let Ok(path) = env::var("KHITMEE_NATIVE_DATA_DIR") {
        if !path.trim().is_empty() {
            return std::path::PathBuf::from(path);
        }
    }
    if let Ok(path) = env::var("KHITMEE_STATE_DIR") {
        if !path.trim().is_empty() {
            return std::path::PathBuf::from(path).join("catalog");
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        if !local.is_empty() {
            return std::path::PathBuf::from(local).join("Khitmee").join("catalog");
        }
    }
    env::temp_dir().join("khitmee-native-pilot")
}

#[cfg(feature = "encrypted-catalog")]
fn catalog_scope(
    base_url: &str,
    username: &str,
    warehouse: &str,
    price_list: &str,
    customer: Option<&str>,
) -> String {
    serde_json::to_string(&["erp", base_url, username, warehouse, price_list, customer.unwrap_or("")])
        .unwrap_or_else(|_| format!("erp|{base_url}|{username}|{warehouse}|{price_list}|{}", customer.unwrap_or("")))
}

#[cfg(feature = "encrypted-catalog")]
fn quarantine_corrupt_catalog(db_path: &std::path::Path) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for suffix in ["", "-wal", "-shm"] {
        let candidate = if suffix.is_empty() {
            db_path.to_path_buf()
        } else {
            let mut raw = db_path.as_os_str().to_os_string();
            raw.push(suffix);
            std::path::PathBuf::from(raw)
        };
        if candidate.exists() {
            let mut quarantined = candidate.as_os_str().to_os_string();
            quarantined.push(format!(".corrupt-{stamp}"));
            let _ = std::fs::rename(&candidate, quarantined);
        }
    }
}

#[cfg(feature = "encrypted-catalog")]
fn is_corrupt_key_error(err: &(dyn std::error::Error + 'static)) -> bool {
    if err.downcast_ref::<std::io::Error>().is_some() {
        return false;
    }
    let text = err.to_string().to_ascii_lowercase();
    text.contains("invalid catalog key length")
        || text.contains("decrypt")
        || text.contains("dpapi")
        || text.contains("cryptunprotectdata")
}

#[cfg(feature = "encrypted-catalog")]
fn open_catalog_store_with_recovery(
    key_path: &std::path::Path,
    db_path: &std::path::Path,
) -> Result<EncryptedStore, Box<dyn std::error::Error + Send + Sync>> {
    let key = match load_or_create_key(key_path) {
        Ok(key) => key,
        Err(error) if key_path.exists() && is_corrupt_key_error(error.as_ref()) => {
            quarantine_corrupt_catalog(db_path);
            let _ = std::fs::remove_file(key_path);
            load_or_create_key(key_path)?
        }
        Err(error) => return Err(error),
    };
    match EncryptedStore::open(db_path, &hex_key(&key)) {
        Ok(store) => Ok(store),
        Err(error) if db_path.exists() && khitmee_catalog::is_corruption_error(error.as_ref()) => {
            quarantine_corrupt_catalog(db_path);
            EncryptedStore::open(db_path, &hex_key(&key))
        }
        Err(error) => Err(error),
    }
}

#[cfg(feature = "encrypted-catalog")]
pub(crate) fn load_live_catalog_scoped(
    client: &ErpClient,
    config: &ErpRuntimeConfig,
    warehouse: &str,
    customer: Option<&str>,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    let data_dir = default_catalog_data_dir();
    let key_path = data_dir.join("catalog.key");
    let db_path = data_dir.join("catalog-live.sqlite");
    let store = open_catalog_store_with_recovery(&key_path, &db_path)?;
    let scope = catalog_scope(&config.base_url, &config.username, warehouse, &config.price_list, customer);
    let prior_token = store.sync_token(&scope)?;
    sync_live_catalog_with_client(client, config, warehouse, customer, &store, &scope, &prior_token)
}

#[cfg(feature = "encrypted-catalog")]
fn sync_live_catalog_with_client(
    client: &ErpClient,
    config: &ErpRuntimeConfig,
    warehouse: &str,
    customer: Option<&str>,
    store: &EncryptedStore,
    scope: &str,
    prior_token: &str,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    let payload = match client.sync_catalog(
        warehouse,
        &config.price_list,
        if prior_token.is_empty() {
            None
        } else {
            Some(prior_token)
        },
        customer,
    ) {
        Ok(payload) => payload,
        Err(error) => {
            if !khitmee_erp::is_session_expired_error(error.as_ref())
                && store.item_count(scope).unwrap_or(0) > 0
            {
                return store.rows(scope);
            }
            return Err(error);
        }
    };
    if payload.get("complete").and_then(|value| value.as_bool()) == Some(false) {
        return Err("ERP catalog response is incomplete for the server catalog cap".into());
    }
    let items = serde_json::from_value::<Vec<CatalogItem>>(
        payload
            .get("items")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
    )?;
    let reset = payload
        .get("reset")
        .and_then(|value| value.as_bool())
        .unwrap_or_else(|| prior_token.is_empty());
    let sync_token = payload
        .get("sync_token")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    if !reset && sync_token.is_empty() {
        return Err("ERP catalog delta response is missing sync_token".into());
    }
    store.apply_sync(scope, reset, sync_token, &items)?;
    store.rows(scope)
}

pub(crate) fn apply_context_catalog(state: &mut PilotState, rows: Vec<CatalogItem>) {
    if state.counter_submission_pending() {
        return;
    }
    state.by_code = rows
        .iter()
        .filter(|row| !row.deleted)
        .map(|row| (row.item_code.clone(), row.clone()))
        .collect();
    state.catalog_size = rows.len();
    state.catalog = CatalogIndex::rebuild(rows);
    for line in &mut state.lines {
        if let Some(current) = state.by_code.get(&line.item.item_code) {
            line.item = current.clone();
        }
    }
}

pub(crate) fn load_catalog(
    catalog_rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    if ErpRuntimeConfig::from_env().is_some() {
        // Counter boot syncs the configured or default warehouse in the background.
        return Ok(Vec::new());
    }
    load_fixture_catalog(catalog_rows)
}

pub(crate) fn label_model(rows: &[(String, String)]) -> ModelRc<SharedString> {
    Rc::new(VecModel::from(
        rows.iter()
            .map(|(label, _)| SharedString::from(label.as_str()))
            .collect::<Vec<_>>(),
    ))
    .into()
}

pub(crate) fn choice_rows(
    value: &serde_json::Value,
    key: &str,
    label_key: &str,
    blank: Option<&str>,
) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(label) = blank {
        rows.push((label.to_owned(), String::new()));
    }
    if let Some(items) = value.as_array() {
        rows.extend(items.iter().filter_map(|row| {
            let name = row.get(key)?.as_str()?.to_owned();
            let label = row
                .get(label_key)
                .and_then(|value| value.as_str())
                .unwrap_or(name.as_str())
                .to_owned();
            Some((label, name))
        }));
    }
    rows
}

pub(crate) type CounterContextChoices = (
    Vec<(String, String)>,
    Vec<(String, String)>,
    Vec<(String, String)>,
    String,
    String,
    String,
);

pub(crate) fn fallback_counter_context() -> CounterContextChoices {
    (
        vec![("Dist Hub 1".into(), "Dist Hub 1 - KMD".into())],
        vec![
            ("Choose customer".into(), String::new()),
            ("Khit Customer 0001".into(), "KM-CUST-0001".into()),
        ],
        vec![
            ("No payment / credit".into(), String::new()),
            ("Cash".into(), "Cash".into()),
        ],
        "Standard Selling".into(),
        "http://127.0.0.1:18421/print".into(),
        String::new(),
    )
}

pub(crate) fn empty_counter_context() -> CounterContextChoices {
    (
        Vec::new(),
        vec![("Choose customer".into(), String::new())],
        vec![("No payment / credit".into(), String::new())],
        "Standard Selling".into(),
        "http://127.0.0.1:18421/print".into(),
        String::new(),
    )
}

#[derive(Clone)]
pub(crate) struct CounterBootData {
    pub(crate) client: ErpClient,
    pub(crate) sysdefaults: SysDefaults,
    pub(crate) warehouses: Vec<(String, String)>,
    pub(crate) customers: Vec<(String, String)>,
    pub(crate) customer_currencies: HashMap<String, String>,
    pub(crate) warehouse_companies: HashMap<String, String>,
    pub(crate) sale_term_settings: SaleTermSettings,
    pub(crate) payment_modes: Vec<(String, String)>,
    pub(crate) warehouse: String,
    pub(crate) price_list: String,
    pub(crate) print_endpoint: String,
    pub(crate) print_token: String,
    pub(crate) catalog: Result<Vec<CatalogItem>, String>,
}

pub(crate) fn disambiguate_customer_labels(mut customers: Vec<(String, String)>) -> Vec<(String, String)> {
    let duplicate_names = customers
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .fold(HashMap::<String, usize>::new(), |mut counts, (label, _)| {
            *counts.entry(label.clone()).or_insert(0) += 1;
            counts
        });
    for (label, value) in &mut customers {
        if !value.is_empty() && duplicate_names.get(label).copied().unwrap_or(0) > 1 {
            *label = format!("{} ({})", label, value);
        }
    }
    customers
}

pub(crate) fn pos_profile_warehouse(payload: Option<&serde_json::Value>) -> String {
    payload
        .and_then(|value| value.as_array())
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("warehouse"))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_owned()
}

pub(crate) struct CounterBootDataParts {
    pub(crate) warehouses: Vec<(String, String)>,
    pub(crate) customers: Vec<(String, String)>,
    pub(crate) customer_currencies: HashMap<String, String>,
    pub(crate) warehouse_companies: HashMap<String, String>,
    pub(crate) sale_term_settings: SaleTermSettings,
    pub(crate) payment_modes: Vec<(String, String)>,
    pub(crate) context_default_warehouse: String,
    pub(crate) price_list: String,
    pub(crate) print_endpoint: String,
    pub(crate) print_token: String,
}

fn row_field_map(rows: Option<&serde_json::Value>, key: &str, field: &str) -> HashMap<String, String> {
    rows.and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let key = row.get(key)?.as_str()?;
                    let value = row.get(field)?.as_str()?;
                    (!value.is_empty()).then(|| (key.to_owned(), value.to_owned()))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn parse_counter_context(
    context: &serde_json::Value,
    configured_price_list: &str,
) -> CounterBootDataParts {
    let warehouses = choice_rows(
        context.get("warehouses").unwrap_or(&serde_json::Value::Null),
        "name",
        "warehouse_name",
        None,
    );
    let customers = disambiguate_customer_labels(choice_rows(
        context.get("customers").unwrap_or(&serde_json::Value::Null),
        "name",
        "customer_name",
        Some("Choose customer"),
    ));
    let payment_modes = choice_rows(
        context
            .get("modes_of_payment")
            .unwrap_or(&serde_json::Value::Null),
        "name",
        "name",
        Some("No payment / credit"),
    );
    CounterBootDataParts {
        warehouses,
        customers,
        customer_currencies: row_field_map(context.get("customers"), "name", "default_currency"),
        warehouse_companies: row_field_map(context.get("warehouses"), "name", "company"),
        sale_term_settings: SaleTermSettings::from_counter_context(context),
        payment_modes,
        context_default_warehouse: context
            .get("default_warehouse")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_owned(),
        price_list: context
            .get("default_price_list")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(configured_price_list)
            .to_owned(),
        print_endpoint: context
            .get("print_endpoint")
            .and_then(|value| value.as_str())
            .unwrap_or("http://127.0.0.1:18421/print")
            .to_owned(),
        print_token: context
            .get("print_token")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_owned(),
    }
}

pub(crate) fn fetch_counter_boot_data(
    config: &ErpRuntimeConfig,
    client: ErpClient,
    mode: &str,
    selected_warehouse: &str,
    customer: &str,
) -> Result<CounterBootData, String> {
    let context = khitmee_erp::views::retry_when_busy(|| {
        client.post_method(
            "khitmee_ops.api.search.get_counter_context",
            &serde_json::json!({"mode":mode}),
        )
    }).map_err(|error| format!("warehouses and counter settings: {}", error_summary(&error.to_string())))?;
    let pos_profile_payload = khitmee_erp::views::retry_when_busy(|| {
        client.post_method(
            "frappe.client.get_list",
            &serde_json::json!({
                "doctype": "POS Profile",
                "fields": ["name", "warehouse"],
                "limit_page_length": 1,
                "order_by": "modified desc"
            }),
        )
    }).ok();
    let parts = parse_counter_context(&context, &config.price_list);
    let warehouse = counter_warehouse_for_boot(
        selected_warehouse,
        &config.warehouse,
        &pos_profile_warehouse(pos_profile_payload.as_ref()),
        &parts.context_default_warehouse,
        &parts.warehouses,
    );
    let sysdefaults = client.try_system_defaults()
        .map_err(|error| format!("system defaults: {}", error_summary(&error.to_string())))?;

    #[cfg(feature = "encrypted-catalog")]
    let catalog = if warehouse.is_empty() {
        Err("no accessible warehouse".to_owned())
    } else {
        let customer = (mode == "sales" && warehouse == selected_warehouse && !customer.is_empty())
            .then_some(customer);
        let mut config = config.clone();
        config.price_list.clone_from(&parts.price_list);
        khitmee_erp::views::retry_when_busy(|| {
            load_live_catalog_scoped(&client, &config, &warehouse, customer)
        }).map_err(|error| error_summary(&error.to_string()))
    };
    #[cfg(not(feature = "encrypted-catalog"))]
    let catalog = Err("this build has no live item catalog".to_owned());

    Ok(CounterBootData {
        client,
        sysdefaults,
        warehouses: parts.warehouses,
        customers: parts.customers,
        customer_currencies: parts.customer_currencies,
        warehouse_companies: parts.warehouse_companies,
        sale_term_settings: parts.sale_term_settings,
        payment_modes: parts.payment_modes,
        warehouse,
        price_list: parts.price_list,
        print_endpoint: parts.print_endpoint,
        print_token: parts.print_token,
        catalog,
    })
}

fn counter_warehouse_for_boot(
    selected: &str,
    configured: &str,
    pos_profile: &str,
    user_default: &str,
    warehouses: &[(String, String)],
) -> String {
    if !selected.is_empty() && warehouse_choice_index(warehouses, selected).is_some() {
        selected.to_owned()
    } else {
        choose_default_warehouse(configured, pos_profile, user_default, warehouses)
    }
}

fn warehouse_choice_index(warehouses: &[(String, String)], warehouse: &str) -> Option<usize> {
    warehouses.iter().position(|(_, value)| value == warehouse)
}

pub(crate) fn filter_customer_rows(rows: &[(String, String)], filter: &str) -> Vec<(String, String)> {
    let folded = filter.trim().to_lowercase();
    rows.iter()
        .filter(|(label, value)| {
            // The blank "Choose customer" row is not a match for typed text, so
            // Enter picks the first matching customer.
            folded.is_empty()
                || (!value.is_empty()
                    && (label.to_lowercase().contains(&folded)
                        || value.to_lowercase().contains(&folded)))
        })
        .cloned()
        .collect()
}

pub(crate) fn sync_counter_choice_models(app: &AppWindow, state: &PilotState) {
    app.set_warehouse_options(label_model(&state.warehouses));
    app.set_customer_options(label_model(&state.customers));
    app.set_payment_options(label_model(&state.payment_modes));
    // The web counter offers exactly these two printer types.
    app.set_print_format_options(label_model(&[
        ("Voucher 80mm".to_owned(), "voucher".to_owned()),
        ("Canon A4".to_owned(), "a4".to_owned()),
    ]));
    let mut target_rows = vec![("Choose target warehouse".to_owned(), String::new())];
    target_rows.extend(state.warehouses.iter().cloned());
    app.set_target_warehouse_options(label_model(&target_rows));
}

pub(crate) fn apply_counter_boot_data(
    app: &AppWindow,
    state: &mut PilotState,
    data: CounterBootData,
) -> Option<String> {
    state.erp_client = Some(data.client);
    state.sysdefaults = data.sysdefaults;
    crate::format::set_site_sysdefaults(state.sysdefaults.clone());
    state.warehouses = data.warehouses;
    state.customers = data.customers;
    state.customer_currencies = data.customer_currencies;
    state.warehouse_companies = data.warehouse_companies;
    state.sale_term_settings = data.sale_term_settings;
    state.payment_modes = data.payment_modes;
    state.price_list = data.price_list;
    state.print_endpoint = data.print_endpoint;
    state.print_token = data.print_token;
    state.warehouse = data.warehouse;
    let (rows, catalog_error) = match data.catalog {
        Ok(rows) => (rows, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    apply_context_catalog(state, rows);
    sync_counter_choice_models(app, state);
    let source = warehouse_choice_index(&state.warehouses, &state.warehouse);
    app.set_counter_warehouse_index(source.map_or(0, |index| index as i32));
    let target = warehouse_choice_index(&state.warehouses, &state.target_warehouse);
    if target.is_none() {
        state.target_warehouse.clear();
    }
    app.set_counter_target_index(target.map_or(0, |index| index as i32 + 1));
    let payment = state.payment_modes.iter().position(|(_, value)| value == &state.payment_mode);
    if payment.is_none() {
        state.payment_mode.clear();
    }
    app.set_counter_payment_index(payment.map_or(0, |index| index as i32));
    app.set_search_results(search_model(&state.catalog, ""));
    // Totals drawn before boot had no site currency yet.
    refresh_voucher(app, state);
    catalog_error
}

#[cfg(test)]
mod tests {
    use super::{
        add_item_to_draft, apply_context_catalog, counter_warehouse_for_boot, filter_customer_rows,
        fixture_invoice_detail_doc, fixture_invoices, grouped_qty, invoice_error_text,
        invoice_item_lookup_request, money_text,
        parse_counter_context, pos_profile_warehouse, voucher_model, warehouse_choice_index,
    };
    use crate::PilotState;
    use khitmee_catalog::CatalogItem;
    use khitmee_erp::counter_sale::SaleTerms;
    use khitmee_erp::sysdefaults::SysDefaults;
    use serde_json::json;
    use slint::Model;

    fn priced_item(rate: f64) -> CatalogItem {
        serde_json::from_value(json!({"item_code": "ITEM-1", "rate": rate})).unwrap()
    }

    fn sale_with_priced_line() -> PilotState {
        let mut state = PilotState {
            warehouse: "Shop - KMD".into(),
            customer: "Customer A".into(),
            price_list: "Standard Selling".into(),
            counter_draft_mode: Some("sales"),
            counter_boot_mode: Some("sales"),
            client_voucher_id: "original-voucher".into(),
            ..PilotState::default()
        };
        apply_context_catalog(&mut state, vec![priced_item(12.50)]);
        add_item_to_draft(&mut state, priced_item(12.50));
        state
    }

    #[test]
    fn submitting_draft_keeps_lines_and_totals_stable_until_erp_replies() {
        let mut state = sale_with_priced_line();
        let id = state.start_counter_submission("sales").unwrap();
        assert!(state.counter_lines_mut().is_none());
        assert!(!state.switch_counter_mode("transfer"));
        add_item_to_draft(&mut state, priced_item(12.50));
        apply_context_catalog(&mut state, vec![priced_item(25.00)]);
        assert_eq!(state.counter_totals(false), (1.0, Some(12.50)));
        assert!(state.start_counter_submission("sales").is_none());
        assert!(!state.finish_counter_submission("stale-reply", true));
        assert!(state.finish_counter_submission(&id, false));
        assert_eq!(state.start_counter_submission("sales").as_deref(), Some(id.as_str()));
    }

    #[test]
    fn posted_voucher_can_never_be_reopened_by_a_late_completion() {
        let mut state = sale_with_priced_line();
        let posted = state.start_counter_submission("sales").unwrap();
        assert!(state.finish_counter_submission(&posted, true));
        assert_eq!(state.counter_totals(false), (0.0, Some(0.0)));
        assert!(state.start_counter_submission("sales").is_none());
        add_item_to_draft(&mut state, priced_item(12.50));
        let next = state.start_counter_submission("sales").unwrap();
        assert_ne!(next, posted);
        assert!(!state.finish_counter_submission(&posted, true));
        assert_eq!(state.counter_totals(false), (1.0, Some(12.50)));
    }

    #[test]
    fn voucher_quantity_text_matches_the_accepted_fractional_quantity() {
        let mut state = sale_with_priced_line();
        let terms = state.counter_sale_terms();
        for (accepted, expected) in [(0.0004, "0.0004"), (0.9999, "0.9999"), (0.005, "0.005")] {
            state.lines[0].qty = accepted;
            let row = voucher_model(&state.lines, false, &terms).row_data(0).unwrap();
            assert_eq!(row.qty_text.as_str(), expected);
        }
    }

    #[test]
    fn selected_warehouse_survives_route_changes_and_reordered_boot_choices() {
        let mut state = sale_with_priced_line();
        let warehouses = vec![
            ("Default".into(), "Default - KMD".into()),
            ("Shop".into(), "Shop - KMD".into()),
        ];
        for mode in ["transfer", "sales"] {
            assert!(state.switch_counter_mode(mode));
            let from_boot = counter_warehouse_for_boot(
                &state.warehouse, "Default - KMD", "Default - KMD", "Default - KMD", &warehouses,
            );
            assert_eq!(from_boot, "Shop - KMD");
            assert_eq!(warehouse_choice_index(&warehouses, &from_boot), Some(1));
            state.warehouse = from_boot;
        }
    }

    #[test]
    fn catalog_refresh_reprices_draft_and_keeps_submission_closed_until_complete() {
        let mut state = sale_with_priced_line();
        state.counter_boot_pending = Some("sales");
        assert!(!state.counter_can_submit("sales"));
        apply_context_catalog(&mut state, vec![priced_item(17.25)]);
        state.counter_boot_pending = None;
        assert_eq!(state.counter_totals(false), (1.0, Some(17.25)));
        assert!(state.counter_can_submit("sales"));
        apply_context_catalog(&mut state, Vec::new());
        assert!(!state.counter_can_submit("sales"));
    }

    #[test]
    fn transfer_uses_warehouse_valuation_and_can_submit_after_loading() {
        let mut state = PilotState {
            warehouse: "Dist Hub 2".into(),
            target_warehouse: "Dist Hub 1".into(),
            counter_draft_mode: Some("transfer"),
            counter_boot_mode: Some("transfer"),
            ..PilotState::default()
        };
        let first = priced_item(100.0);
        let second: CatalogItem = serde_json::from_value(json!({"item_code": "ITEM-2", "rate": 200.0})).unwrap();
        apply_context_catalog(&mut state, vec![first.clone(), second.clone()]);
        add_item_to_draft(&mut state, first);
        add_item_to_draft(&mut state, second);
        state.lines[0].qty = 8.0;
        state.lines[1].qty = 3.0;
        assert_eq!(state.counter_totals(true), (11.0, None));
        assert_eq!(voucher_model(&state.lines, true, &SaleTerms::fallback()).row_data(0).unwrap().rate_text, "—");
        assert!(!state.counter_can_submit("transfer"));

        state.counter_boot_pending = Some("transfer");
        state.lines[0].valuation_rate = Some(26.25);
        state.lines[1].valuation_rate = Some(2.5);
        assert!(!state.counter_can_submit("transfer"));
        state.counter_boot_pending = None;
        let first_row = voucher_model(&state.lines, true, &SaleTerms::fallback()).row_data(0).unwrap();
        assert_eq!(first_row.rate_value, "26.25");
        assert_eq!(first_row.rate_text.as_str(), super::counter_money(26.25));
        assert_eq!(first_row.amount_text.as_str(), super::counter_money(210.0));
        assert_eq!(state.counter_totals(true), (11.0, Some(217.5)));
        assert!(state.counter_can_submit("transfer"));

        state.lines[1].valuation_rate = Some(0.0);
        assert_eq!(state.counter_totals(true), (11.0, Some(210.0)));
        assert!(state.counter_can_submit("transfer"));
        state.target_warehouse.clone_from(&state.warehouse);
        assert!(!state.counter_can_submit("transfer"));
    }

    #[test]
    fn invoice_b_load_blocks_edits_and_cancel_on_invoice_a() {
        let mut state = PilotState {
            invoice_detail_name: "INV-A".into(),
            invoice_detail_doc: Some(json!({"name": "INV-A", "docstatus": 0})),
            ..PilotState::default()
        };
        let a = state.invoice_generation.current();
        assert!(state.invoice_detail_can_edit(3));
        state.invoice_item_lookup_pending = true;
        assert!(!state.invoice_detail_can_edit(3));
        assert!(!state.invoice_detail_can_edit(2));
        state.invoice_detail_name = "INV-B".into();
        assert!(!state.invoice_detail_can_edit(3));
        let b = state.invalidate_invoice_detail();
        assert!(state.invoice_detail_doc.is_none());
        assert!(!state.invoice_item_lookup_pending);
        assert!(!state.is_current_invoice_load(3, a));
        assert!(state.is_current_invoice_load(3, b));
        assert!(!state.invoice_detail_can_edit(3));
        assert!(!state.invoice_detail_can_cancel(3));
        state.invoice_detail_doc = Some(json!({"name": "INV-B", "docstatus": 1}));
        assert!(!state.invoice_detail_can_edit(3));
        assert!(state.invoice_detail_can_cancel(3));
    }

    #[test]
    fn direct_invoice_item_lookup_uses_the_invoice_pricing_context() {
        let invoice = json!({
            "name": "INV-A", "company": "KMD", "customer": "Customer A", "currency": "USD",
            "selling_price_list": "Regional Selling", "set_warehouse": "Shop", "items": [
                {"item_code": "ITEM-OLD", "warehouse": "Outlet"},
            ],
        });
        let request = invoice_item_lookup_request(&invoice, 0, "ITEM-NEW").unwrap();
        assert_eq!(request["ctx"]["item_code"], "ITEM-NEW");
        assert_eq!(request["ctx"]["warehouse"], "Outlet");
        assert_eq!(request["ctx"]["selling_price_list"], "Regional Selling");
        assert_eq!(request["ctx"]["customer"], "Customer A");
        assert_eq!(request["doc"], invoice);
        assert!(invoice_item_lookup_request(&invoice, 0, "ITEM-OLD").is_none());
        assert!(invoice_item_lookup_request(&invoice, 1, "ITEM-NEW").is_none());
    }

    #[test]
    fn counter_money_uses_the_site_currency_and_symbol() {
        let site = SysDefaults {
            default_currency: "USD".into(),
            currency_symbol: "$".into(),
            ..SysDefaults::default()
        };
        assert_eq!(money_text(1_082.44, Some(&site)), "$ 1,082.44");
    }

    #[test]
    fn counter_money_is_bare_until_the_site_currency_is_known() {
        assert_eq!(money_text(1_082.44, None), "1,082.44");
        assert_eq!(money_text(0.0, None), "0.00");
    }

    #[test]
    fn counter_quantity_is_grouped_without_trailing_zeros() {
        let site = SysDefaults::default();
        assert_eq!(grouped_qty(17_702.0, &site), "17,702");
        assert_eq!(grouped_qty(2.5, &site), "2.5");
        assert_eq!(grouped_qty(0.125, &site), "0.125");
    }

    #[test]
    fn invoice_errors_never_show_the_raw_response_body() {
        let error = |text: &str| std::io::Error::other(text.to_owned());
        assert_eq!(
            invoice_error_text(&error(r#"HTTP 429 Too Many Requests: {"error":"x"}"#)),
            "The server is busy (too many requests). Try again in a moment."
        );
        assert_eq!(
            invoice_error_text(&error(r#"HTTP 500 Internal Server Error: {"error":"x"}"#)),
            "Sales Invoice request failed: HTTP 500 Internal Server Error"
        );
    }

    #[test]
    fn customer_filter_drops_the_blank_row_once_text_is_typed() {
        let rows = vec![
            ("Choose customer".to_owned(), String::new()),
            ("Khit Customer 0007".to_owned(), "KM-CUST-0007".to_owned()),
        ];
        assert_eq!(filter_customer_rows(&rows, "").len(), 2);
        assert_eq!(filter_customer_rows(&rows, "0007"), vec![rows[1].clone()]);
        assert!(filter_customer_rows(&rows, "choose").is_empty());
    }

    #[test]
    fn counter_context_preserves_live_rows_and_defaults() {
        let parts = parse_counter_context(&json!({
            "warehouses": [{"name":"Shop - KMD","warehouse_name":"Shop"}],
            "customers": [{"name":"KM-CUST-0001","customer_name":"Khit Customer 0001"}],
            "modes_of_payment": [{"name":"Cash"}],
            "default_warehouse": "Shop - KMD",
            "default_price_list": "Standard Selling",
            "print_endpoint": "http://printer/print",
            "print_token": "token"
        }), "Configured Selling");
        assert_eq!(parts.warehouses, vec![("Shop".to_owned(), "Shop - KMD".to_owned())]);
        assert_eq!(parts.customers.len(), 2);
        assert_eq!(parts.payment_modes.len(), 2);
        assert_eq!(parts.context_default_warehouse, "Shop - KMD");
        assert_eq!(parts.price_list, "Standard Selling");
    }


    #[test]
    fn counter_context_terms_drive_native_precision_customer_currency_and_payable_total() {
        let parts = parse_counter_context(&json!({
            "warehouses": [{"name":"Shop - KMD","warehouse_name":"Shop","company":"Fixture Company"}],
            "customers": [{"name":"Customer A","customer_name":"Customer A","default_currency":"MMK"}],
            "sale_terms": {
                "rounding_method": "Banker's Rounding (legacy)",
                "rounded_total_enabled": true,
                "default_currency": "USD",
                "company_currencies": {"Fixture Company": "USD"},
                "currencies": {
                    "MMK": {
                        "rate_precision": 3,
                        "amount_precision": 3,
                        "total_precision": 3,
                        "rounded_total_precision": 3,
                        "smallest_currency_fraction_value": null
                    }
                }
            }
        }), "Standard Selling");
        assert_eq!(parts.customer_currencies.get("Customer A"), Some(&"MMK".to_owned()));
        assert_eq!(parts.warehouse_companies.get("Shop - KMD"), Some(&"Fixture Company".to_owned()));

        let mut state = PilotState {
            warehouse: "Shop - KMD".into(),
            customer: "Customer A".into(),
            customer_currencies: parts.customer_currencies,
            warehouse_companies: parts.warehouse_companies,
            sale_term_settings: parts.sale_term_settings,
            ..PilotState::default()
        };
        apply_context_catalog(&mut state, vec![priced_item(1.234)]);
        add_item_to_draft(&mut state, priced_item(1.234));
        let terms = state.counter_sale_terms();
        assert_eq!(terms.line_amount_f64(1.0, 1.234), 1.234);
        let row = voucher_model(&state.lines, false, &terms).row_data(0).unwrap();
        assert_eq!(row.rate_value, "1.234");
        assert_eq!(state.counter_totals(false), (1.0, Some(1.0)));

        state.lines = vec![state.lines[0].clone(); 101];
        for line in &mut state.lines {
            line.item.rate = 333.0;
            line.qty = 0.5;
        }
        assert_eq!(state.counter_totals(false), (50.5, Some(16816.0)));
    }

    #[test]
    fn counter_context_tolerates_missing_sections() {
        let parts = parse_counter_context(&json!({}), "Standard Selling");
        assert!(parts.warehouses.is_empty());
        assert_eq!(parts.customers.len(), 1);
        assert_eq!(parts.payment_modes.len(), 1);
        assert_eq!(parts.price_list, "Standard Selling");
    }

    #[test]
    fn transfer_context_keeps_the_configured_price_list() {
        let parts = parse_counter_context(&json!({"mode": "transfer"}), "Regional Selling");
        assert_eq!(parts.price_list, "Regional Selling");
    }


    #[test]
    fn fixture_invoice_detail_doc_populates_totals_and_items() {
        let invoices = fixture_invoices(2);
        let doc = fixture_invoice_detail_doc(&invoices, &invoices[0].name);
        assert_eq!(doc["name"].as_str(), Some(invoices[0].name.as_str()));
        assert_eq!(doc["customer"].as_str(), Some(invoices[0].customer.as_str()));
        assert_eq!(doc["items"].as_array().map(|rows| rows.len()), Some(2));
        assert_eq!(doc["grand_total"].as_f64(), Some(invoices[0].total));
    }

    #[test]
    fn pos_profile_warehouse_reads_first_row() {
        assert_eq!(
            pos_profile_warehouse(Some(&json!([{"warehouse":"Shop - KMD"}]))),
            "Shop - KMD"
        );
        assert_eq!(pos_profile_warehouse(Some(&json!([]))), "");
        assert_eq!(pos_profile_warehouse(None), "");
    }
}
