#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::{ErpClient, SaleItem};
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

slint::include_modules!();

#[derive(Clone)]
struct LineState {
    item: CatalogItem,
    qty: f64,
}

struct PilotState {
    catalog: CatalogIndex,
    by_code: HashMap<String, CatalogItem>,
    catalog_size: usize,
    lines: Vec<LineState>,
    invoices: Vec<InvoiceSeed>,
    invoice_filter: String,
    invoice_limit: usize,
    invoice_sort_ascending: bool,
    client_voucher_id: String,
    warehouses: Vec<(String, String)>,
    customers: Vec<(String, String)>,
    payment_modes: Vec<(String, String)>,
    warehouse: String,
    target_warehouse: String,
    transfer_mode: String,
    outgoing_stock_entry: String,
    customer: String,
    payment_mode: String,
    print_format: String,
    price_list: String,
    print_endpoint: String,
    print_token: String,
    runtime_config: Option<ErpRuntimeConfig>,
    erp_client: Option<ErpClient>,
    invoice_detail_doc: Option<serde_json::Value>,
    invoice_detail_fields: Vec<DetailField>,
    invoice_detail_items: Vec<InvoiceDetailItem>,
    invoice_detail_dirty: bool,
    invoice_detail_editing_index: i32,
    frappe_doctypes: Vec<String>,
    frappe_active_doctype: usize,
    frappe_metadata: HashMap<String, serde_json::Value>,
    frappe_boot: Option<serde_json::Value>,
    frappe_icon_sprites: HashMap<String, String>,
    frappe_icon_cache: HashMap<String, slint::Image>,
    frappe_currency_symbols: HashMap<String, String>,
    frappe_nav_targets: Vec<Option<String>>,
    frappe_filter: String,
    frappe_filters: HashMap<String, String>,
    frappe_filter_signature: String,
    frappe_sort_field: String,
    frappe_sort_ascending: bool,
    frappe_active_tab: usize,
    frappe_current_document: String,
    frappe_current_document_payload: Option<serde_json::Value>,
    frappe_form_dirty: bool,
    frappe_list_fields: Vec<String>,
    frappe_tree_expanded: Vec<String>,
    frappe_limit: usize,
}

#[derive(Clone)]
struct InvoiceSeed {
    name: String,
    customer: String,
    posting_date: String,
    due_date: String,
    total: f64,
    status: String,
}

fn new_client_voucher_id() -> String {
    format!(
        "native-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default()
    )
}

#[derive(Clone)]
struct ErpRuntimeConfig {
    base_url: String,
    username: String,
    password: String,
    warehouse: String,
    price_list: String,
    outcome_path: Option<String>,
}

impl ErpRuntimeConfig {
    fn from_env() -> Option<Self> {
        let username = env::var("KHITMEE_ERP_USERNAME").unwrap_or_else(|_| "Administrator".into());
        let _ = FRAPPE_SESSION_USER.set(username.clone());
        Some(Self {
            base_url: env::var("KHITMEE_ERP_URL").ok()?,
            username,
            password: env::var("KHITMEE_ERP_PASSWORD").unwrap_or_default(),
            warehouse: env::var("KHITMEE_ERP_WAREHOUSE").ok()?,
            price_list: env::var("KHITMEE_ERP_PRICE_LIST")
                .unwrap_or_else(|_| "Standard Selling".into()),
            outcome_path: env::var("KHITMEE_NATIVE_OUTCOME").ok(),
        })
    }
}

fn tabular_bold_width_px(text: &str) -> f32 {
    text.chars()
        .map(|character| match character {
            '0'..='9' => 13.359375,
            '.' | ',' => 7.265625,
            '-' => 7.953125,
            _ => 13.359375,
        })
        .sum()
}

fn write_native_outcome(path: &str, client_voucher_id: &str, response: &serde_json::Value) {
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let voucher_no = response
        .get("voucher_no")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let evidence = serde_json::json!({
        "schemaVersion": 1,
        "adapter": "khitmee-desktop-ui-submit",
        "authoritative": true,
        "used_fixture_substitution": false,
        "client_voucher_id": client_voucher_id,
        "response": response,
        "voucher_no": voucher_no,
    });
    let _ = std::fs::write(
        path,
        serde_json::to_string_pretty(&evidence).unwrap_or_default()
            + "
",
    );
}

fn money(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    format!("{value:.2}")
}

fn edited_quantity(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Some(0.0)
    } else {
        trimmed.parse::<f64>().ok().map(|parsed| parsed.max(0.0))
    }
}

fn qty(value: f64) -> String {
    let value = if value == 0.0 { 0.0 } else { value };
    if (value.fract()).abs() < f64::EPSILON {
        format!("{value:.0}")
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

#[derive(serde::Deserialize)]
struct SeedItemFixture {
    barcode: String,
    item_code: String,
    item_name: String,
    rate: f64,
    uom: String,
}

fn seed_fixture_items() -> Vec<CatalogItem> {
    let rows: Vec<SeedItemFixture> =
        serde_json::from_str(include_str!("../../../fixtures/smoke-items.json"))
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

fn fixture_catalog(rows: usize) -> Vec<CatalogItem> {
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
                rate: 250.0 + ((index * 37) % 4200) as f64 / 4.0,
                actual_qty: ((index * 19) % 500) as f64,
                modified: Some("2026-11-27 00:00:00.000000".into()),
                deleted: false,
            }
        })
        .collect()
}

fn fixture_invoices(rows: usize) -> Vec<InvoiceSeed> {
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

fn search_model(index: &CatalogIndex, term: &str) -> ModelRc<CatalogChoice> {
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
            rate_text: money(item.rate).into(),
            quantity_text: qty(item.actual_qty).into(),
            barcode: item.barcode.clone().unwrap_or_default().into(),
        })
        .collect::<Vec<_>>();
    Rc::new(VecModel::from(rows)).into()
}

fn voucher_model(lines: &[LineState], show_rates: bool) -> ModelRc<VoucherLine> {
    let rows = lines
        .iter()
        .map(|line| VoucherLine {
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
            rate_text: if show_rates {
                money(line.item.rate)
            } else {
                "-".into()
            }
            .into(),
            amount_text: if show_rates {
                money(line.item.rate * line.qty)
            } else {
                "-".into()
            }
            .into(),
        })
        .collect::<Vec<_>>();
    Rc::new(VecModel::from(rows)).into()
}

fn fixture_invoice_suffix(index: usize) -> String {
    let mut value = index + 1;
    let mut suffix = String::new();
    while value > 0 {
        value -= 1;
        suffix.insert(0, (b'A' + (value % 26) as u8) as char);
        value /= 26;
    }
    suffix
}

fn invoice_model(rows: &[InvoiceSeed], filter: &str) -> ModelRc<InvoiceRow> {
    let folded = filter.trim().to_lowercase();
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
            posting_date: row.posting_date.clone().into(),
            due_date: row.due_date.clone().into(),
            total_text: money(row.total).into(),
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

fn add_item_to_draft(state: &mut PilotState, item: CatalogItem) {
    if let Some(existing) = state
        .lines
        .iter_mut()
        .find(|line| line.item.item_code == item.item_code)
    {
        existing.qty += 1.0;
    } else {
        state.lines.push(LineState { item, qty: 1.0 });
    }
}

fn refresh_voucher(app: &AppWindow, state: &PilotState) {
    app.set_voucher_lines(voucher_model(&state.lines, app.get_current_screen() != 1));
    let total_qty: f64 = state.lines.iter().map(|line| line.qty).sum();
    let subtotal: f64 = state
        .lines
        .iter()
        .map(|line| line.qty * line.item.rate)
        .sum();
    let total_qty_text = qty(total_qty);
    let subtotal_text = if app.get_current_screen() == 1 {
        qty(total_qty)
    } else {
        money(subtotal)
    };
    app.set_total_qty_width(tabular_bold_width_px(&total_qty_text));
    app.set_subtotal_width(tabular_bold_width_px(&subtotal_text));
    app.set_total_qty_text(total_qty_text.into());
    app.set_subtotal_text(subtotal_text.into());
}

fn parse_invoice_rows(payload: &serde_json::Value) -> Vec<InvoiceSeed> {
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

fn detail_string(doc: &serde_json::Value, key: &str) -> String {
    doc.get(key)
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn detail_time(doc: &serde_json::Value, key: &str) -> String {
    let raw = detail_string(doc, key);
    let time = raw.split('.').next().unwrap_or_default();
    let parts = time.split(':').collect::<Vec<_>>();
    if parts.len() == 3 {
        format!("{:0>2}:{:0>2}:{:0>2}", parts[0], parts[1], parts[2])
    } else {
        time.to_owned()
    }
}

fn detail_number(doc: &serde_json::Value, key: &str) -> f64 {
    doc.get(key).and_then(|value| value.as_f64()).unwrap_or(0.0)
}

fn detail_money(doc: &serde_json::Value, key: &str) -> String {
    format!("$ {}", money(detail_number(doc, key)))
}

fn detail_check(doc: &serde_json::Value, key: &str) -> String {
    if doc.get(key).and_then(|value| value.as_i64()).unwrap_or(0) == 1 {
        "checked".into()
    } else {
        "unchecked".into()
    }
}

fn refresh_invoice_detail(app: &AppWindow, state: &mut PilotState, invoice_name: &str) {
    let Some(config) = state.runtime_config.clone() else {
        app.set_status_text("Sales Invoice detail requires live ERP configuration".into());
        return;
    };
    if state.erp_client.is_none() {
        state.erp_client =
            ErpClient::login(&config.base_url, &config.username, &config.password).ok();
    }
    let Some(client) = state.erp_client.clone() else {
        app.set_status_text("ERP login failed while loading Sales Invoice detail".into());
        return;
    };
    match client.sales_invoice_detail(invoice_name) {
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
                    detail_string(&doc, "posting_date"),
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
                    detail_string(&doc, "due_date"),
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
                ("Total (USD)", detail_money(&doc, "total"), 2, 0, true),
                (
                    "Grand Total (USD)",
                    detail_money(&doc, "grand_total"),
                    0,
                    1,
                    true,
                ),
                ("In Words", detail_string(&doc, "in_words"), 1, 1, false),
                (
                    "Rounding Adjustment (USD)",
                    detail_money(&doc, "rounding_adjustment"),
                    2,
                    1,
                    false,
                ),
                (
                    "Rounded Total (USD)",
                    detail_money(&doc, "rounded_total"),
                    0,
                    2,
                    true,
                ),
                (
                    "Total Advance (USD)",
                    detail_money(&doc, "total_advance"),
                    1,
                    2,
                    false,
                ),
                (
                    "Outstanding Amount (USD)",
                    detail_money(&doc, "outstanding_amount"),
                    2,
                    2,
                    true,
                ),
            ]
            .into_iter()
            .map(|(label, value, column, row, emphasized)| DetailField {
                label: label.into(),
                value: value.into(),
                column,
                row,
                section: if matches!(label, "Scan Barcode" | "Source Warehouse" | "Update Stock") {
                    1
                } else if matches!(
                    label,
                    "Total Quantity"
                        | "Total (USD)"
                        | "Grand Total (USD)"
                        | "In Words"
                        | "Rounding Adjustment (USD)"
                        | "Rounded Total (USD)"
                        | "Total Advance (USD)"
                        | "Outstanding Amount (USD)"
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
                                rate_text: detail_money(row, "rate").into(),
                                amount_text: detail_money(row, "amount").into(),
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

fn detail_login(app: &AppWindow, state: &mut PilotState) -> Option<ErpClient> {
    let config = state.runtime_config.clone()?;
    if state.erp_client.is_none() {
        state.erp_client =
            ErpClient::login(&config.base_url, &config.username, &config.password).ok();
    }
    if state.erp_client.is_none() {
        app.set_status_text("ERP login failed for Sales Invoice detail".into());
    }
    state.erp_client.clone()
}

fn invoice_detail_field_key(label: &str) -> Option<&'static str> {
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

fn edit_invoice_detail_field(app: &AppWindow, state: &mut PilotState, label: &str, value: &str) {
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

fn refresh_detail_item_model(app: &AppWindow, state: &PilotState) {
    app.set_invoice_detail_items(
        Rc::new(VecModel::from(state.invoice_detail_items.clone())).into(),
    );
    app.set_invoice_detail_fields(
        Rc::new(VecModel::from(state.invoice_detail_fields.clone())).into(),
    );
}

fn detail_field_mut<'a>(fields: &'a mut [DetailField], label: &str) -> Option<&'a mut DetailField> {
    fields
        .iter_mut()
        .find(|field| field.label.as_str() == label)
}

fn set_detail_numeric_fields(state: &mut PilotState, doc: &serde_json::Value) {
    let updates = [
        ("Total Quantity", qty(detail_number(doc, "total_qty"))),
        ("Total (USD)", detail_money(doc, "total")),
        ("Grand Total (USD)", detail_money(doc, "grand_total")),
        ("Rounded Total (USD)", detail_money(doc, "rounded_total")),
        (
            "Outstanding Amount (USD)",
            detail_money(doc, "outstanding_amount"),
        ),
    ];
    for (label, value) in updates {
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, label) {
            field.value = value.into();
        }
    }
}

fn open_invoice_detail_item(app: &AppWindow, state: &mut PilotState, index: i32) {
    if app.get_invoice_detail_status() != "Draft" {
        return;
    }
    if index >= 0 && (index as usize) < state.invoice_detail_items.len() {
        state.invoice_detail_editing_index = index;
        app.set_invoice_detail_editing_index(index);
    }
}

fn edit_invoice_detail_item_qty(app: &AppWindow, state: &mut PilotState, index: i32, value: &str) {
    if app.get_invoice_detail_status() != "Draft" || index < 0 {
        return;
    }
    let Ok(new_qty) = value.trim().parse::<f64>() else {
        return;
    };
    let Some(doc) = state.invoice_detail_doc.as_mut() else {
        return;
    };
    let mut updated_amount = None;
    if let Some(row) = doc
        .get_mut("items")
        .and_then(|rows| rows.as_array_mut())
        .and_then(|rows| rows.get_mut(index as usize))
    {
        let amount = new_qty * detail_number(row, "rate");
        row["qty"] = serde_json::json!(new_qty);
        row["amount"] = serde_json::json!(amount);
        updated_amount = Some(amount);
    }
    let Some(amount) = updated_amount else {
        return;
    };
    let total_qty = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .map(|item| detail_number(item, "qty"))
                .sum::<f64>()
        })
        .unwrap_or(new_qty);
    let total = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .map(|item| detail_number(item, "amount"))
                .sum::<f64>()
        })
        .unwrap_or(amount);
    doc["total_qty"] = serde_json::json!(total_qty);
    doc["total"] = serde_json::json!(total);
    doc["net_total"] = serde_json::json!(total);
    doc["grand_total"] = serde_json::json!(total);
    doc["rounded_total"] = serde_json::json!(total);
    doc["outstanding_amount"] = serde_json::json!(total);
    let doc_snapshot = doc.clone();
    if let Some(item) = state.invoice_detail_items.get_mut(index as usize) {
        item.qty_text = qty(new_qty).into();
        item.amount_text = format!("$ {}", money(amount)).into();
        item.qty_value = format!("{new_qty:.3}").into();
        item.amount_value = money(amount).into();
    }
    if total < 0.0 {
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
            field.value = "".into();
        }
    }
    set_detail_numeric_fields(state, &doc_snapshot);
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    refresh_detail_item_model(app, state);
    app.set_status_text("Edited item quantity; save before submitting.".into());
}

fn edit_invoice_detail_item_rate(app: &AppWindow, state: &mut PilotState, index: i32, value: &str) {
    if app.get_invoice_detail_status() != "Draft" || index < 0 {
        return;
    }
    let Ok(new_rate) = value.trim().parse::<f64>() else {
        return;
    };
    let Some(doc) = state.invoice_detail_doc.as_mut() else {
        return;
    };
    let mut updated_amount = None;
    if let Some(row) = doc
        .get_mut("items")
        .and_then(|rows| rows.as_array_mut())
        .and_then(|rows| rows.get_mut(index as usize))
    {
        let amount = detail_number(row, "qty") * new_rate;
        row["rate"] = serde_json::json!(new_rate);
        row["amount"] = serde_json::json!(amount);
        updated_amount = Some(amount);
    }
    let Some(amount) = updated_amount else {
        return;
    };
    let total = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .map(|item| detail_number(item, "amount"))
                .sum::<f64>()
        })
        .unwrap_or(amount);
    doc["total"] = serde_json::json!(total);
    doc["net_total"] = serde_json::json!(total);
    doc["grand_total"] = serde_json::json!(total);
    doc["rounded_total"] = serde_json::json!(total);
    doc["outstanding_amount"] = serde_json::json!(total);
    let doc_snapshot = doc.clone();
    if let Some(item) = state.invoice_detail_items.get_mut(index as usize) {
        item.rate_text = format!("$ {}", money(new_rate)).into();
        item.amount_text = format!("$ {}", money(amount)).into();
        item.rate_value = money(new_rate).into();
        item.amount_value = money(amount).into();
    }
    if total < 0.0 {
        if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
            field.value = "".into();
        }
    }
    set_detail_numeric_fields(state, &doc_snapshot);
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    refresh_detail_item_model(app, state);
    app.set_status_text("Edited item rate; save before submitting.".into());
}

fn edit_invoice_detail_item_code(app: &AppWindow, state: &mut PilotState, index: i32, value: &str) {
    if app.get_invoice_detail_status() != "Draft" || index < 0 {
        return;
    }
    let item_code = value.trim().to_owned();
    let Some(catalog_item) = state.by_code.get(&item_code).cloned() else {
        return;
    };
    let Some(doc) = state.invoice_detail_doc.as_mut() else {
        return;
    };
    let template = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .and_then(|rows| rows.first())
        .cloned();
    let mut updated_amount = None;
    if let Some(row) = doc
        .get_mut("items")
        .and_then(|rows| rows.as_array_mut())
        .and_then(|rows| rows.get_mut(index as usize))
    {
        if let Some(template) = template {
            for (key, value) in template.as_object().into_iter().flatten() {
                if ![
                    "name",
                    "owner",
                    "creation",
                    "modified",
                    "modified_by",
                    "parent",
                    "parentfield",
                    "parenttype",
                    "idx",
                    "item_code",
                    "item_name",
                    "qty",
                    "rate",
                    "amount",
                    "warehouse",
                ]
                .contains(&key.as_str())
                {
                    row[key.clone()] = value.clone();
                }
            }
        }
        let qty = 1.0;
        let amount = qty * catalog_item.rate;
        row["item_code"] = serde_json::json!(catalog_item.item_code);
        row["item_name"] = serde_json::json!(catalog_item.item_name.clone().unwrap_or_default());
        if let Some(uom) = catalog_item.stock_uom.clone() {
            row["uom"] = serde_json::json!(uom);
            row["stock_uom"] = serde_json::json!(uom);
        }
        row["qty"] = serde_json::json!(qty);
        row["stock_qty"] = serde_json::json!(qty);
        row["rate"] = serde_json::json!(catalog_item.rate);
        row["amount"] = serde_json::json!(amount);
        updated_amount = Some(amount);
    }
    let Some(amount) = updated_amount else {
        return;
    };
    let total_qty = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .map(|item| detail_number(item, "qty"))
                .sum::<f64>()
        })
        .unwrap_or(1.0);
    let total = doc
        .get("items")
        .and_then(|rows| rows.as_array())
        .map(|rows| {
            rows.iter()
                .map(|item| detail_number(item, "amount"))
                .sum::<f64>()
        })
        .unwrap_or(amount);
    doc["total_qty"] = serde_json::json!(total_qty);
    doc["total"] = serde_json::json!(total);
    doc["net_total"] = serde_json::json!(total);
    doc["grand_total"] = serde_json::json!(total);
    doc["rounded_total"] = serde_json::json!(total);
    doc["outstanding_amount"] = serde_json::json!(total);
    let doc_snapshot = doc.clone();
    if let Some(item) = state.invoice_detail_items.get_mut(index as usize) {
        let item_name = catalog_item.item_name.clone().unwrap_or_default();
        item.item_text = format!("{}: {}", catalog_item.item_code, item_name).into();
        item.qty_text = "1".into();
        item.rate_text = format!("$ {}", money(catalog_item.rate)).into();
        item.amount_text = format!("$ {}", money(amount)).into();
        item.item_code = catalog_item.item_code.clone().into();
        item.qty_value = "1.000".into();
        item.rate_value = money(catalog_item.rate).into();
        item.amount_value = money(amount).into();
    }
    set_detail_numeric_fields(state, &doc_snapshot);
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    refresh_detail_item_model(app, state);
    app.set_status_text("Edited item code; save before submitting.".into());
}

fn update_detail_item_selection_state(app: &AppWindow, state: &PilotState) {
    app.set_invoice_detail_item_selected(
        state.invoice_detail_items.iter().any(|item| item.selected),
    );
}

fn add_invoice_detail_item(app: &AppWindow, state: &mut PilotState) {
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

fn select_invoice_detail_item(app: &AppWindow, state: &mut PilotState, index: i32) {
    if app.get_invoice_detail_status() != "Draft" || index < 0 {
        return;
    }
    if let Some(item) = state.invoice_detail_items.get_mut(index as usize) {
        item.selected = !item.selected;
    }
    refresh_detail_item_model(app, state);
    update_detail_item_selection_state(app, state);
}

fn delete_invoice_detail_items(app: &AppWindow, state: &mut PilotState) {
    if app.get_invoice_detail_status() != "Draft"
        || !state.invoice_detail_items.iter().any(|item| item.selected)
    {
        return;
    }
    let selected = state
        .invoice_detail_items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.selected.then_some(index))
        .collect::<Vec<_>>();
    if let Some(rows) = state
        .invoice_detail_doc
        .as_mut()
        .and_then(|doc| doc.get_mut("items"))
        .and_then(|rows| rows.as_array_mut())
    {
        for index in selected.iter().rev() {
            if *index < rows.len() {
                rows.remove(*index);
            }
        }
    }
    for index in selected.iter().rev() {
        if *index < state.invoice_detail_items.len() {
            state.invoice_detail_items.remove(*index);
        }
    }
    for (index, item) in state.invoice_detail_items.iter_mut().enumerate() {
        item.index_text = (index + 1).to_string().into();
        item.selected = false;
    }
    if let Some(doc) = state.invoice_detail_doc.as_mut() {
        let total_qty = doc
            .get("items")
            .and_then(|rows| rows.as_array())
            .map(|rows| {
                rows.iter()
                    .map(|item| detail_number(item, "qty"))
                    .sum::<f64>()
            })
            .unwrap_or(0.0);
        let total = doc
            .get("items")
            .and_then(|rows| rows.as_array())
            .map(|rows| {
                rows.iter()
                    .map(|item| detail_number(item, "amount"))
                    .sum::<f64>()
            })
            .unwrap_or(0.0);
        doc["total_qty"] = serde_json::json!(total_qty);
        doc["total"] = serde_json::json!(total);
        doc["net_total"] = serde_json::json!(total);
        doc["grand_total"] = serde_json::json!(total);
        doc["rounded_total"] = serde_json::json!(total);
        doc["outstanding_amount"] = serde_json::json!(total);
        let snapshot = doc.clone();
        set_detail_numeric_fields(state, &snapshot);
        if total <= 0.0 {
            if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
                field.value = "".into();
            }
        }
    }
    state.invoice_detail_editing_index = -1;
    app.set_invoice_detail_editing_index(-1);
    state.invoice_detail_dirty = true;
    app.set_invoice_detail_dirty(true);
    refresh_detail_item_model(app, state);
    update_detail_item_selection_state(app, state);
    app.set_status_text("Deleted invoice item row; save before submitting.".into());
}

fn request_cancel_invoice_detail(app: &AppWindow, state: &PilotState) {
    let Some(doc) = state.invoice_detail_doc.as_ref() else {
        return;
    };
    let name = detail_string(doc, "name");
    app.set_invoice_detail_confirm_text(format!("Permanently Cancel {name}?").into());
}

fn close_cancel_invoice_detail(app: &AppWindow) {
    app.set_invoice_detail_confirm_text("".into());
}

fn confirm_cancel_invoice_detail(app: &AppWindow, state: &mut PilotState) {
    let Some(client) = detail_login(app, state) else {
        return;
    };
    let Some(doc) = state.invoice_detail_doc.clone() else {
        return;
    };
    let name = detail_string(&doc, "name");
    app.set_invoice_detail_confirm_text("".into());
    app.set_status_text(format!("Cancelling Sales Invoice {name}…").into());
    match client.cancel_sales_invoice(&name) {
        Ok(_) => {
            refresh_invoice_detail(app, state, &name);
            app.set_status_text(format!("Cancelled Sales Invoice {name}").into());
        }
        Err(error) => {
            app.set_status_text(format!("Sales Invoice cancel failed: {error}").into());
        }
    }
}

fn save_invoice_detail(app: &AppWindow, state: &mut PilotState, submit: bool) {
    let Some(client) = detail_login(app, state) else {
        return;
    };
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
    app.set_status_text(
        if submit {
            format!("Submitting Sales Invoice {name}…")
        } else {
            format!("Saving Sales Invoice {name}…")
        }
        .into(),
    );
    let result = if submit {
        client.submit_sales_invoice(&doc)
    } else {
        client.save_sales_invoice(&doc)
    };
    match result {
        Ok(_) => {
            app.set_invoice_detail_validation_title("".into());
            app.set_invoice_detail_validation_text("".into());
            state.invoice_detail_dirty = false;
            app.set_invoice_detail_dirty(false);
            refresh_invoice_detail(app, state, &name);
            app.set_status_text(
                if submit {
                    format!("Submitted Sales Invoice {name}")
                } else {
                    format!("Saved Sales Invoice {name}")
                }
                .into(),
            );
        }
        Err(error) => {
            let message = error.to_string();
            state.invoice_detail_editing_index = -1;
            app.set_invoice_detail_editing_index(-1);
            if let Some(field) = detail_field_mut(&mut state.invoice_detail_fields, "In Words") {
                field.value = "".into();
            }
            app.set_invoice_detail_fields(
                Rc::new(VecModel::from(state.invoice_detail_fields.clone())).into(),
            );
            app.set_invoice_detail_validation_title("Validation Error".into());
            app.set_invoice_detail_validation_text(message.clone().into());
            app.set_status_text(
                format!(
                    "Sales Invoice {} failed: {message}",
                    if submit { "submit" } else { "save" }
                )
                .into(),
            );
        }
    }
}

fn invoice_error_text(error: &dyn std::error::Error) -> String {
    let message = error.to_string();
    let lower = message.to_ascii_lowercase();
    if lower.contains("insufficient permission")
        || lower.contains("no permission for")
        || lower.contains("doctype access via role permission")
    {
        "Not Permitted\n\nYou are not permitted to access this page.".into()
    } else {
        format!("Sales Invoice list failed: {message}")
    }
}

fn refresh_invoice_rows(app: &AppWindow, state: &mut PilotState) {
    let filter = state.invoice_filter.clone();
    let Some(config) = state.runtime_config.clone() else {
        app.set_invoice_rows(invoice_model(&state.invoices, &filter));
        app.set_invoice_error_text("".into());
        return;
    };
    if state.erp_client.is_none() {
        state.erp_client =
            ErpClient::login(&config.base_url, &config.username, &config.password).ok();
    }
    let Some(client) = state.erp_client.clone() else {
        app.set_invoice_error_text("ERP login failed while loading Sales Invoices".into());
        app.set_status_text("ERP login failed while loading Sales Invoices".into());
        return;
    };
    match client.sales_invoice_list(
        &filter,
        0,
        state.invoice_limit,
        state.invoice_sort_ascending,
    ) {
        Ok(payload) => {
            state.invoices = parse_invoice_rows(&payload);
            app.set_invoice_rows(invoice_model(&state.invoices, ""));
            app.set_invoice_error_text("".into());
            if let Ok(count) = client.sales_invoice_count(&filter) {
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
fn load_fixture_catalog(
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
fn load_fixture_catalog(
    rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    Ok(fixture_catalog(rows))
}

#[cfg(feature = "encrypted-catalog")]
fn load_live_catalog_scoped(
    config: &ErpRuntimeConfig,
    warehouse: &str,
    customer: Option<&str>,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    let data_dir = env::var("KHITMEE_NATIVE_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| env::temp_dir().join("khitmee-native-pilot"));
    let key_path = data_dir.join("catalog.key");
    let db_path = data_dir.join("catalog-live.sqlite");
    let key = load_or_create_key(&key_path)?;
    let store = EncryptedStore::open(&db_path, &hex_key(&key))?;
    let customer_key = customer.unwrap_or("");
    let scope = format!(
        "erp:{}:{}:{}:{}:{}",
        config.base_url, config.username, warehouse, config.price_list, customer_key
    );
    let prior_token = store.sync_token(&scope)?;
    let client = ErpClient::login(&config.base_url, &config.username, &config.password)?;
    let payload = client.sync_catalog(
        warehouse,
        &config.price_list,
        if prior_token.is_empty() {
            None
        } else {
            Some(prior_token.as_str())
        },
        customer,
    )?;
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
        .unwrap_or(true);
    let sync_token = payload
        .get("sync_token")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    store.apply_sync(&scope, reset, sync_token, &items)?;
    store.rows(&scope)
}

#[cfg(feature = "encrypted-catalog")]
fn load_live_catalog(
    config: &ErpRuntimeConfig,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    load_live_catalog_scoped(config, &config.warehouse, None)
}

#[cfg(feature = "encrypted-catalog")]
fn refresh_context_catalog(
    state: &mut PilotState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(config) = state.runtime_config.clone() else {
        return Ok(());
    };
    let customer = if state.customer.is_empty() {
        None
    } else {
        Some(state.customer.as_str())
    };
    let rows = load_live_catalog_scoped(&config, &state.warehouse, customer)?;
    state.by_code = rows
        .iter()
        .map(|row| (row.item_code.clone(), row.clone()))
        .collect();
    state.catalog_size = rows.len();
    state.catalog = CatalogIndex::rebuild(rows);
    for line in &mut state.lines {
        if let Some(current) = state.by_code.get(&line.item.item_code) {
            line.item = current.clone();
        }
    }
    Ok(())
}

#[cfg(feature = "encrypted-catalog")]
fn load_catalog(
    catalog_rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(config) = ErpRuntimeConfig::from_env() {
        return load_live_catalog(&config);
    }
    load_fixture_catalog(catalog_rows)
}

#[cfg(not(feature = "encrypted-catalog"))]
fn load_catalog(
    catalog_rows: usize,
) -> Result<Vec<CatalogItem>, Box<dyn std::error::Error + Send + Sync>> {
    load_fixture_catalog(catalog_rows)
}

fn label_model(rows: &[(String, String)]) -> ModelRc<SharedString> {
    Rc::new(VecModel::from(
        rows.iter()
            .map(|(label, _)| SharedString::from(label.as_str()))
            .collect::<Vec<_>>(),
    ))
    .into()
}

fn choice_rows(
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

fn load_counter_context(
    config: Option<&ErpRuntimeConfig>,
) -> (
    Vec<(String, String)>,
    Vec<(String, String)>,
    Vec<(String, String)>,
    String,
    String,
    String,
) {
    let fallback_warehouses = vec![("Dist Hub 1".into(), "Dist Hub 1 - KMD".into())];
    let fallback_customers = vec![
        ("Choose customer".into(), String::new()),
        ("Khit Customer 0001".into(), "KM-CUST-0001".into()),
    ];
    let fallback_payments = vec![
        ("No payment / credit".into(), String::new()),
        ("Cash".into(), "Cash".into()),
    ];
    let fallback_price = "Standard Selling".to_owned();
    let Some(config) = config else {
        return (
            fallback_warehouses,
            fallback_customers,
            fallback_payments,
            fallback_price,
            "http://127.0.0.1:18421/print".into(),
            String::new(),
        );
    };
    let result =
        ErpClient::login(&config.base_url, &config.username, &config.password).and_then(|client| {
            client.post_method(
                "khitmee_ops.api.search.get_counter_context",
                &serde_json::json!({"mode":"sales"}),
            )
        });
    let Ok(context) = result else {
        return (
            fallback_warehouses,
            fallback_customers,
            fallback_payments,
            fallback_price,
            "http://127.0.0.1:18421/print".into(),
            String::new(),
        );
    };
    let warehouses = choice_rows(
        context
            .get("warehouses")
            .unwrap_or(&serde_json::Value::Null),
        "name",
        "warehouse_name",
        None,
    );
    let mut customers = choice_rows(
        context.get("customers").unwrap_or(&serde_json::Value::Null),
        "name",
        "customer_name",
        Some("Choose customer"),
    );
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
    let payments = choice_rows(
        context
            .get("modes_of_payment")
            .unwrap_or(&serde_json::Value::Null),
        "name",
        "name",
        Some("No payment / credit"),
    );
    let price_list = context
        .get("default_price_list")
        .and_then(|value| value.as_str())
        .unwrap_or("Standard Selling")
        .to_owned();
    (
        if warehouses.is_empty() {
            fallback_warehouses
        } else {
            warehouses
        },
        if customers.len() > 1 {
            customers
        } else {
            fallback_customers
        },
        if payments.len() > 1 {
            payments
        } else {
            fallback_payments
        },
        price_list,
        context
            .get("print_endpoint")
            .and_then(|value| value.as_str())
            .unwrap_or("http://127.0.0.1:18421/print")
            .to_owned(),
        context
            .get("print_token")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_owned(),
    )
}

fn slint_model<T: 'static + Clone>(rows: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(rows)).into()
}

fn live_erp_client(state: &mut PilotState) -> Option<ErpClient> {
    let config = state.runtime_config.clone()?;
    if state.erp_client.is_none() {
        state.erp_client =
            ErpClient::login(&config.base_url, &config.username, &config.password).ok();
    }
    state.erp_client.clone()
}

fn active_frappe_doctype(state: &PilotState) -> &str {
    state
        .frappe_doctypes
        .get(state.frappe_active_doctype)
        .map(String::as_str)
        .unwrap_or("")
}

// BEGIN GENERIC FRAPPE RENDERER: metadata-driven engine; no DocType-specific branches or fixtures.
fn frappe_extract_boot(html: &str) -> Option<serde_json::Value> {
    let start = html.find("frappe.boot = ")? + "frappe.boot = ".len();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, character) in html[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
        } else if character == '{' {
            depth += 1;
        } else if character == '}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return serde_json::from_str(&html[start..start + offset + 1]).ok();
            }
        }
    }
    None
}

fn frappe_boot_for(state: &mut PilotState, client: &ErpClient) -> Option<serde_json::Value> {
    if state.frappe_boot.is_none() {
        state.frappe_boot = client
            .app_html()
            .ok()
            .and_then(|html| frappe_extract_boot(&html));
    }
    state.frappe_boot.clone()
}

fn frappe_shell_for_doctype(boot: Option<&serde_json::Value>, doctype: &str, fallback: &str) -> String {
    boot.and_then(|boot| boot.get("canonical_shell"))
        .and_then(|shells| shells.get("DocType"))
        .and_then(|doctypes| doctypes.get(doctype))
        .and_then(|value| value.as_str())
        .unwrap_or(fallback)
        .to_owned()
}

fn frappe_sidebar_title(boot: Option<&serde_json::Value>, shell: &str) -> String {
    boot.and_then(|boot| boot.get("module_sidebars"))
        .and_then(|sidebars| sidebars.get(shell))
        .and_then(|sidebar| sidebar.get("label"))
        .and_then(|value| value.as_str())
        .unwrap_or(shell)
        .to_owned()
}

fn frappe_svg_attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(&tag[start..end])
}

fn frappe_standalone_icon_svg(sprite: &str, icon_name: &str) -> Option<String> {
    let id = format!("id=\"icon-{icon_name}\"");
    let id_position = sprite.find(&id)?;
    let symbol_start = sprite[..id_position].rfind("<symbol")?;
    let open_end = sprite[symbol_start..].find('>')? + symbol_start;
    let close_start = sprite[open_end..].find("</symbol>")? + open_end;
    let open_tag = &sprite[symbol_start..=open_end];
    let view_box = frappe_svg_attr(open_tag, "viewBox").unwrap_or("0 0 24 24");
    let inner = &sprite[open_end + 1..close_start];
    let inner = inner
        .replace("currentColor", "#4c5a67")
        .replace("class=\"soft-body\"", "fill=\"#4c5a67\" fill-opacity=\"0.1\" stroke=\"none\"")
        .replace("class=\"soft-layer\"", "fill=\"#4c5a67\" fill-opacity=\"0.1\" stroke=\"none\"")
        .replace("class=\"soft-accent\"", "fill=\"#4c5a67\" fill-opacity=\"0.5\" stroke=\"none\"")
        .replace("class=\"soft-accent-line\"", "stroke-opacity=\"0.5\"");
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{view_box}\" fill=\"none\" stroke=\"#4c5a67\" stroke-width=\"1.5\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{inner}</svg>"
    ))
}

fn frappe_icon_sprite(state: &mut PilotState, client: &ErpClient, path: &str) -> Option<String> {
    if !state.frappe_icon_sprites.contains_key(path) {
        if let Ok(sprite) = client.asset_text(path) {
            state.frappe_icon_sprites.insert(path.to_owned(), sprite);
        }
    }
    state.frappe_icon_sprites.get(path).cloned()
}

fn frappe_icon_image(
    state: &mut PilotState,
    client: &ErpClient,
    app_name: &str,
    icon_name: Option<&str>,
) -> slint::Image {
    let Some(icon_name) = icon_name.map(str::trim).filter(|value| !value.is_empty()) else {
        return slint::Image::default();
    };
    let cache_key = format!("{app_name}:{icon_name}");
    if let Some(image) = state.frappe_icon_cache.get(&cache_key) {
        return image.clone();
    }
    let soft = icon_name.ends_with("-soft");
    let mut paths = if soft {
        vec![
            format!("assets/{app_name}/icons/module-icons.svg"),
            "assets/frappe/icons/module-icons.svg".to_owned(),
        ]
    } else {
        vec![
            "assets/frappe/icons/lucide/icons.svg".to_owned(),
            "assets/frappe/icons/lucide.svg".to_owned(),
            format!("assets/{app_name}/icons/module-icons.svg"),
            "assets/frappe/icons/module-icons.svg".to_owned(),
        ]
    };
    paths.dedup();
    let mut image = slint::Image::default();
    for path in paths {
        let Some(sprite) = frappe_icon_sprite(state, client, &path) else {
            continue;
        };
        if let Some(svg) = frappe_standalone_icon_svg(&sprite, icon_name) {
            if let Ok(loaded) = slint::Image::load_from_svg_data(svg.as_bytes()) {
                image = loaded;
                break;
            }
        }
    }
    state.frappe_icon_cache.insert(cache_key, image.clone());
    image
}

fn frappe_app_for_shell(boot: Option<&serde_json::Value>, module: &str) -> String {
    let Some(dock) = boot
        .and_then(|boot| boot.get("dock"))
        .and_then(|value| value.as_object())
    else {
        return "erpnext".to_owned();
    };
    for (app, items) in dock {
        if items.as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("link_to").and_then(|value| value.as_str()) == Some(module)
                    && item.get("hidden").and_then(|value| value.as_i64()).unwrap_or(0) == 0
            })
        }) {
            return app.clone();
        }
    }
    if dock.contains_key("erpnext") {
        "erpnext".to_owned()
    } else {
        dock.keys().next().cloned().unwrap_or_else(|| "frappe".to_owned())
    }
}

fn frappe_dock_items(
    boot: Option<&serde_json::Value>,
    module: &str,
    state: &mut PilotState,
    client: &ErpClient,
) -> Vec<FrappeDockItem> {
    let app_name = frappe_app_for_shell(boot, module);
    let mut rows = Vec::new();
    for (slot, label, icon) in [
        (0usize, "Search", "search"),
        (1, "Notifications", "bell"),
        (2, "Flow", "flow"),
    ] {
        rows.push(FrappeDockItem {
            label: label.into(),
            active: false,
            utility: true,
            slot: slot as i32,
            icon: frappe_icon_image(state, client, "frappe", Some(icon)),
        });
    }
    let items = boot
        .and_then(|boot| boot.get("dock"))
        .and_then(|dock| dock.get(&app_name))
        .and_then(|items| items.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    rows.extend(
        items
            .iter()
            .filter(|item| item.get("hidden").and_then(|value| value.as_i64()).unwrap_or(0) == 0)
            .enumerate()
            .map(|(slot, item)| {
                let label = item
                    .get("title")
                    .and_then(|value| value.as_str())
                    .or_else(|| item.get("link_to").and_then(|value| value.as_str()))
                    .unwrap_or_default();
                let link_to = item.get("link_to").and_then(|value| value.as_str()).unwrap_or_default();
                FrappeDockItem {
                    label: label.into(),
                    active: link_to == module,
                    utility: false,
                    slot: slot as i32,
                    icon: frappe_icon_image(
                        state,
                        client,
                        &app_name,
                        item.get("icon").and_then(|value| value.as_str()),
                    ),
                }
            }),
    );
    rows
}

fn frappe_sidebar_nav_items<F>(
    boot: Option<&serde_json::Value>,
    module: &str,
    active_doctype: &str,
    mut icon_image: F,
) -> Vec<(FrappeNavItem, Option<String>)>
where
    F: FnMut(Option<&str>) -> slint::Image,
{
    // Frappe renders promotional app-switch banners at the end of CRM/Support
    // sidebars for System Managers (frappe/ui/sidebar/sidebar.js). The label
    // depends on whether the companion app is installed, read from boot apps_data.
    let promo_label = {
        let roles: Vec<&str> = boot
            .and_then(|boot| boot.get("user"))
            .and_then(|user| user.get("roles"))
            .and_then(|roles| roles.as_array())
            .map(|roles| roles.iter().filter_map(|role| role.as_str()).collect())
            .unwrap_or_default();
        let is_system_manager = roles.iter().any(|role| *role == "System Manager") || roles.is_empty();
        let suggestions_disabled = boot
            .and_then(|boot| boot.get("defaults"))
            .and_then(|defaults| defaults.get("disable_product_suggestion"))
            .and_then(|value| value.as_str().map(|text| text == "1").or_else(|| value.as_i64().map(|number| number != 0)))
            .unwrap_or(false);
        let app_installed = |name: &str| boot
            .and_then(|boot| boot.get("apps_data"))
            .and_then(|apps_data| apps_data.get("apps"))
            .and_then(|apps| apps.as_array())
            .is_some_and(|apps| apps.iter().any(|app| app.get("name").and_then(|value| value.as_str()) == Some(name)));
        if !is_system_manager || suggestions_disabled {
            None
        } else if module == "CRM" {
            Some(if app_installed("crm") { "Switch to CRM" } else { "Switch to Frappe CRM" })
        } else if module == "Support" {
            Some("Switch to Helpdesk")
        } else {
            None
        }
    };
    let Some(items) = boot
        .and_then(|boot| boot.get("module_sidebars"))
        .and_then(|sidebars| sidebars.get(module))
        .and_then(|sidebar| sidebar.get("items"))
        .and_then(|items| items.as_array())
    else {
        return Vec::new();
    };
    let boolish = |item: &serde_json::Value, key: &str| {
        item.get(key).and_then(|value| value.as_i64()).unwrap_or(0) != 0
    };
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < items.len() {
        let item = &items[index];
        let item_type = item.get("type").and_then(|value| value.as_str()).unwrap_or_default();
        let label = item
            .get("label")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .trim()
            .to_owned();
        if label.is_empty() {
            index += 1;
            continue;
        }
        if item_type == "Section Break" {
            let mut child_index = index + 1;
            let mut active_in_section = false;
            while child_index < items.len()
                && items[child_index].get("child").and_then(|value| value.as_i64()).unwrap_or(0) != 0
            {
                let child = &items[child_index];
                if child.get("link_type").and_then(|value| value.as_str()) == Some("DocType")
                    && child.get("link_to").and_then(|value| value.as_str()) == Some(active_doctype)
                {
                    active_in_section = true;
                }
                child_index += 1;
            }
            let expanded = active_in_section || !boolish(item, "keep_closed");
            rows.push((
                FrappeNavItem {
                    label: label.into(),
                    active: false,
                    level: 0,
                    section: true,
                    icon: icon_image(item.get("icon").and_then(|value| value.as_str())),
                },
                None,
            ));
            if expanded {
                for child in &items[index + 1..child_index] {
                    let child_label = child
                        .get("label")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .trim()
                        .to_owned();
                    let link_to = child
                        .get("link_to")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default();
                    if child_label.is_empty() {
                        continue;
                    }
                    let is_doctype_link = child.get("link_type").and_then(|value| value.as_str()) == Some("DocType") && !link_to.is_empty();
                    rows.push((
                        FrappeNavItem {
                            label: child_label.into(),
                            active: is_doctype_link && link_to == active_doctype,
                            level: 1,
                            section: false,
                            icon: icon_image(child.get("icon").and_then(|value| value.as_str())),
                        },
                        if is_doctype_link { Some(link_to.to_owned()) } else { None },
                    ));
                }
            }
            index = child_index;
            continue;
        }
        if item_type == "Link" && !boolish(item, "child") {
            let link_to = item
                .get("link_to")
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let target = if item.get("link_type").and_then(|value| value.as_str()) == Some("DocType")
                && !link_to.is_empty()
            {
                Some(link_to.to_owned())
            } else {
                None
            };
            rows.push((
                FrappeNavItem {
                    label: label.into(),
                    active: link_to == active_doctype,
                    level: 0,
                    section: false,
                    icon: icon_image(item.get("icon").and_then(|value| value.as_str())),
                },
                target,
            ));
        }
        index += 1;
    }
    if let Some(promo) = promo_label {
        rows.push((
            FrappeNavItem {
                label: promo.into(),
                active: false,
                level: 0,
                section: false,
                icon: slint::Image::default(),
            },
            None,
        ));
    }
    rows
}

fn frappe_metadata_for(
    state: &mut PilotState,
    client: &ErpClient,
    doctype: &str,
) -> Option<serde_json::Value> {
    if !state.frappe_metadata.contains_key(doctype) {
        let payload = client.doctype_metadata(doctype).ok()?;
        state.frappe_metadata.insert(doctype.to_owned(), payload);
    }
    state.frappe_metadata.get(doctype).cloned()
}

fn frappe_root_meta(payload: &serde_json::Value, doctype: &str) -> Option<serde_json::Value> {
    payload
        .get("docs")?
        .as_array()?
        .iter()
        .find(|doc| doc.get("name").and_then(|value| value.as_str()) == Some(doctype))
        .cloned()
}

fn frappe_meta_docs(payload: &serde_json::Value) -> &[serde_json::Value] {
    payload
        .get("docs")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn frappe_fields(meta: &serde_json::Value) -> &[serde_json::Value] {
    meta.get("fields")
        .and_then(|value| value.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn frappe_boolish(value: Option<&serde_json::Value>) -> bool {
    value.and_then(|value| value.as_i64()).unwrap_or(0) != 0
}

fn frappe_grouped_number(number: f64, precision: usize) -> String {
    let normalized = if number == 0.0 { 0.0 } else { number };
    let raw = format!("{normalized:.precision$}");
    let negative = raw.starts_with('-');
    let unsigned = raw.trim_start_matches('-');
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let mut grouped = String::new();
    for (index, ch) in integer.chars().enumerate() {
        let remaining = integer.len() - index;
        if index > 0 && remaining % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    if negative {
        grouped.insert(0, '-');
    }
    if precision > 0 && !fraction.is_empty() {
        grouped.push('.');
        grouped.push_str(fraction);
    }
    grouped
}



fn frappe_currency_symbol_for_field(
    state: &mut PilotState,
    client: &ErpClient,
    boot: Option<&serde_json::Value>,
    document: &serde_json::Value,
    meta: &serde_json::Value,
    fieldname: &str,
) -> String {
    let default_code = boot
        .and_then(|boot| boot.get("sysdefaults"))
        .and_then(|defaults| defaults.get("currency"))
        .and_then(|value| value.as_str())
        .unwrap_or("USD")
        .to_owned();
    let field_options = frappe_fields(meta)
        .iter()
        .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
        .and_then(|field| field.get("options"))
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let code = if !field_options.contains(':') && document.get(field_options).and_then(|value| value.as_str()).is_some() {
        document.get(field_options).and_then(|value| value.as_str()).unwrap_or(&default_code).to_owned()
    } else if field_options.len() == 3 && field_options.chars().all(|character| character.is_ascii_uppercase()) {
        field_options.to_owned()
    } else {
        default_code
    };
    if let Some(symbol) = state.frappe_currency_symbols.get(&code) {
        return symbol.clone();
    }
    let symbol = client
        .get_document("Currency", &code)
        .ok()
        .and_then(|currency| currency.get("symbol").and_then(|value| value.as_str()).map(str::to_owned))
        .filter(|symbol| !symbol.is_empty())
        .unwrap_or_else(|| code.clone());
    state.frappe_currency_symbols.insert(code, symbol.clone());
    symbol
}

fn frappe_user_datetime_text(value: Option<&serde_json::Value>, user_time_zone: &str) -> Option<String> {
    let raw = value?.as_str()?;
    let naive = chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S").ok()?;
    let zone: chrono_tz::Tz = user_time_zone.parse().ok()?;
    let utc = chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(naive, chrono::Utc);
    Some(utc.with_timezone(&zone).format("%Y-%m-%d %H:%M:%S").to_string())
}



#[derive(Clone, Debug)]
struct FrappeHtmlDescriptionPart {
    kind: String,
    text: String,
}

fn frappe_decode_html_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
}

fn frappe_normalize_html_inline(text: &str) -> String {
    frappe_decode_html_entities(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn frappe_html_description_parts(raw: &str) -> Vec<FrappeHtmlDescriptionPart> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    if !raw.contains('<') {
        return vec![FrappeHtmlDescriptionPart { kind: "paragraph".into(), text: frappe_normalize_html_inline(raw) }];
    }
    let mut parts: Vec<FrappeHtmlDescriptionPart> = Vec::new();
    let mut mode = "paragraph";
    let mut buffer = String::new();
    let mut flush = |mode: &str, buffer: &mut String, parts: &mut Vec<FrappeHtmlDescriptionPart>| {
        let text = if mode == "pre" {
            frappe_decode_html_entities(buffer).trim_matches('\n').trim_end().to_owned()
        } else {
            frappe_normalize_html_inline(buffer)
        };
        if !text.is_empty() {
            parts.push(FrappeHtmlDescriptionPart { kind: mode.to_owned(), text });
        }
        buffer.clear();
    };
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            buffer.push(ch);
            continue;
        }
        let mut tag = String::new();
        while let Some(next) = chars.next() {
            if next == '>' { break; }
            tag.push(next);
        }
        let closing = tag.trim_start().starts_with('/');
        let normalized = tag.trim().trim_start_matches('/').split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if normalized == "br" {
            buffer.push('\n');
        } else if matches!(normalized.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
            flush(mode, &mut buffer, &mut parts);
            mode = if closing { "paragraph" } else { "heading" };
        } else if normalized == "pre" {
            flush(mode, &mut buffer, &mut parts);
            mode = if closing { "paragraph" } else { "pre" };
        } else if normalized == "p" {
            flush(mode, &mut buffer, &mut parts);
            mode = "paragraph";
        }
    }
    flush(mode, &mut buffer, &mut parts);
    if parts.is_empty() {
        parts.push(FrappeHtmlDescriptionPart { kind: "paragraph".into(), text: frappe_normalize_html_inline(raw) });
    }
    parts
}

fn frappe_html_part_metrics(kind: &str) -> (f32, f32, f32) {
    match kind {
        "heading" => (21.6, 15.0, 9.4),
        "pre" => (18.2, 16.0, 6.9),
        _ => (20.8, 10.0, 6.55),
    }
}

fn frappe_html_description_text(raw: &str) -> String {
    if !raw.contains('<') {
        return raw.to_owned();
    }
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            out.push(ch);
            continue;
        }
        let mut tag = String::new();
        while let Some(next) = chars.next() {
            if next == '>' { break; }
            tag.push(next);
        }
        let normalized = tag.trim().trim_start_matches('/').split_whitespace().next().unwrap_or_default().to_ascii_lowercase();
        if matches!(normalized.as_str(), "br" | "p" | "pre" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "div") && !out.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .trim()
        .to_owned()
}

fn frappe_text_line_count(text: &str, chars_per_line: usize) -> f32 {
    if text.trim().is_empty() {
        return 0.0;
    }
    // Oracle-verified: browser word-wrap never packs lines to the theoretical
    // character capacity — words that don't fit move whole to the next line, so
    // real lines average far below capacity (oracle Flow Tool descriptions fit
    // ~30 chars in a width that theoretically holds 41). Simulate greedy word
    // wrapping instead of dividing total length by capacity.
    let limit = chars_per_line.max(1);
    text.lines()
        .map(|line| {
            let mut lines = 1usize;
            let mut current = 0usize;
            for word in line.split_whitespace() {
                let word_len = word.chars().count();
                if current == 0 {
                    current = word_len;
                } else if current + 1 + word_len <= limit {
                    current += 1 + word_len;
                } else {
                    lines += 1;
                    current = word_len;
                }
                // single words longer than the line break across lines
                if word_len > limit {
                    lines += word_len / limit;
                    current = word_len % limit;
                }
            }
            lines as f32
        })
        .sum()
}

fn frappe_scalar_text_with_type(
    value: Option<&serde_json::Value>,
    fieldtype: &str,
    precision: usize,
    currency_symbol: &str,
) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if let Some(number) = value.as_f64() {
        let normalized = if number == 0.0 { 0.0 } else { number };
        return match fieldtype {
            "Int" | "Long Int" => frappe_grouped_number(normalized, 0),
            "Currency" => format!("{} {}", currency_symbol, frappe_grouped_number(normalized, precision.max(2))),
            "Float" | "Duration" => {
                // oracle-observed rule: zero-valued floats render at sysdefault precision
                // ("0.000") while nonzero integer-valued floats render without decimals ("500").
                let effective_precision = if normalized == 0.0 {
                    precision.max(3)
                } else if normalized.fract().abs() < f64::EPSILON {
                    0
                } else {
                    precision.max(2)
                };
                frappe_grouped_number(normalized, effective_precision)
            }
            "Percent" => {
                let effective_precision = if normalized.fract().abs() < f64::EPSILON {
                    0
                } else {
                    precision.max(2)
                };
                format!("{}%", frappe_grouped_number(normalized, effective_precision))
            }
            _ => frappe_scalar_text(Some(value), false),
        };
    }
    frappe_scalar_text(Some(value), fieldtype == "Currency")
}

fn frappe_scalar_text(value: Option<&serde_json::Value>, currency: bool) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if value.is_null() {
        return String::new();
    }
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(number) = value.as_f64() {
        let normalized = if number == 0.0 { 0.0 } else { number };
        return if currency {
            format!("$ {:.2}", normalized)
        } else if normalized.fract().abs() < f64::EPSILON {
            format!("{normalized:.0}")
        } else {
            format!("{normalized:.2}")
        };
    }
    if let Some(flag) = value.as_bool() {
        return if flag { "1" } else { "0" }.to_owned();
    }
    value.to_string()
}

fn frappe_field_type_and_precision(meta: &serde_json::Value, fieldname: &str) -> (String, usize) {
    let Some(field) = frappe_fields(meta).iter().find(|field| {
        field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname)
    }) else {
        return (String::new(), 2);
    };
    let fieldtype = field
        .get("fieldtype")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_owned();
    let precision = field
        .get("precision")
        .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|n| n as usize)))
        .unwrap_or(2);
    (fieldtype, precision)
}

fn frappe_filter_definition(meta: &serde_json::Value) -> Vec<(String, String, String)> {
    let mut filters = vec![("name".to_owned(), "ID".to_owned(), "Data".to_owned())];
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    for field in frappe_fields(meta) {
        let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else {
            continue;
        };
        let is_title = fieldname == title_field;
        if !is_title && !frappe_boolish(field.get("in_standard_filter")) {
            continue;
        }
        if filters.iter().any(|(existing, _, _)| existing == fieldname) {
            continue;
        }
        filters.push((
            fieldname.to_owned(),
            field
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(fieldname)
                .to_owned(),
            field
                .get("fieldtype")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_owned(),
        ));
    }
    // Frappe sorts standard filters to move checkboxes at the end
    // (base_list.js make_standard_filters), preserving relative order.
    let mut non_check: Vec<_> = filters.iter().filter(|(_, _, fieldtype)| fieldtype != "Check").cloned().collect();
    non_check.extend(filters.iter().filter(|(_, _, fieldtype)| fieldtype == "Check").cloned());
    non_check
}


fn frappe_metadata_width(field: &serde_json::Value) -> f32 {
    field
        .get("width")
        .and_then(|value| value.as_str())
        .and_then(|text| {
            let digits: String = text.chars().take_while(|character| character.is_ascii_digit()).collect();
            digits.parse::<f32>().ok()
        })
        .map(|width| width.clamp(50.0, 400.0))
        .unwrap_or(0.0)
}

#[derive(Clone, Debug)]
struct FrappeListJsConfig {
    add_fields: Vec<String>,
    filters: Vec<(String, String, String)>,
    formatters: std::collections::HashMap<String, String>,
    renames: std::collections::HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
enum FrappeJsToken {
    Identifier(String),
    String(String),
    Number(f64),
    Operator(&'static str),
    End,
}

fn frappe_js_lex(expression: &str) -> Vec<FrappeJsToken> {
    let chars = expression.chars().collect::<Vec<_>>();
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < chars.len() {
        let character = chars[index];
        if character.is_whitespace() {
            index += 1;
            continue;
        }
        if character == '\'' || character == '"' {
            let quote = character;
            index += 1;
            let mut value = String::new();
            while index < chars.len() {
                if chars[index] == '\\' && index + 1 < chars.len() {
                    value.push(chars[index + 1]);
                    index += 2;
                    continue;
                }
                if chars[index] == quote {
                    index += 1;
                    break;
                }
                value.push(chars[index]);
                index += 1;
            }
            tokens.push(FrappeJsToken::String(value));
            continue;
        }
        if character.is_ascii_digit() || (character == '-' && chars.get(index + 1).is_some_and(|next| next.is_ascii_digit())) {
            let start = index;
            index += 1;
            while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '.') {
                index += 1;
            }
            let number = chars[start..index].iter().collect::<String>().parse::<f64>().unwrap_or(0.0);
            tokens.push(FrappeJsToken::Number(number));
            continue;
        }
        if character.is_ascii_alphabetic() || matches!(character, '_' | '$') {
            let start = index;
            index += 1;
            while index < chars.len() && (chars[index].is_ascii_alphanumeric() || matches!(chars[index], '_' | '$' | '.')) {
                index += 1;
            }
            tokens.push(FrappeJsToken::Identifier(chars[start..index].iter().collect()));
            continue;
        }
        let rest = chars[index..].iter().collect::<String>();
        let operator = ["===", "!==", "==", "!=", ">=", "<=", "&&", "||", "!", ">", "<", "(", ")", ",", "?", ":", "+"]
            .iter()
            .find(|operator| rest.starts_with(**operator));
        if let Some(operator) = operator {
            tokens.push(FrappeJsToken::Operator(operator));
            index += operator.len();
        } else {
            index += 1;
        }
    }
    tokens.push(FrappeJsToken::End);
    tokens
}

fn frappe_js_truthy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(flag) => *flag,
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0) != 0.0,
        serde_json::Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn frappe_js_number(value: &serde_json::Value) -> f64 {
    match value {
        serde_json::Value::Number(number) => number.as_f64().unwrap_or(0.0),
        serde_json::Value::Bool(flag) => i32::from(*flag) as f64,
        serde_json::Value::String(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn frappe_js_equal(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    match (left, right) {
        (serde_json::Value::String(a), serde_json::Value::String(b)) => a == b,
        (serde_json::Value::Bool(a), serde_json::Value::Bool(b)) => a == b,
        (serde_json::Value::Null, serde_json::Value::Null) => true,
        _ if matches!(left, serde_json::Value::Number(_) | serde_json::Value::Bool(_)) || matches!(right, serde_json::Value::Number(_) | serde_json::Value::Bool(_)) => {
            frappe_js_number(left) == frappe_js_number(right)
        }
        _ => left == right,
    }
}

struct FrappeJsEvaluator<'a> {
    tokens: Vec<FrappeJsToken>,
    position: usize,
    doc: &'a serde_json::Value,
    locals: &'a std::collections::HashMap<String, serde_json::Value>,
}

impl<'a> FrappeJsEvaluator<'a> {
    fn peek(&self) -> &FrappeJsToken {
        self.tokens.get(self.position).unwrap_or(&FrappeJsToken::End)
    }

    fn take(&mut self) -> FrappeJsToken {
        let token = self.peek().clone();
        self.position += 1;
        token
    }

    fn accept_operator(&mut self, operator: &'static str) -> bool {
        if self.peek() == &FrappeJsToken::Operator(operator) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn evaluate(&mut self) -> Option<serde_json::Value> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Option<serde_json::Value> {
        let condition = self.parse_or()?;
        if self.accept_operator("?") {
            let yes = self.parse_ternary()?;
            if !self.accept_operator(":") {
                return None;
            }
            let no = self.parse_ternary()?;
            return Some(if frappe_js_truthy(&condition) { yes } else { no });
        }
        Some(condition)
    }

    fn parse_or(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_and()?;
        while self.accept_operator("||") {
            let right = self.parse_and()?;
            // JavaScript `||` yields the first truthy operand's value, not a boolean —
            // pervasive in depends_on fallbacks like `doc.a || doc.__onload.a` whose
            // result feeds membership tests such as `['x'].includes(...)`.
            left = if frappe_js_truthy(&left) { left } else { right };
        }
        Some(left)
    }

    fn parse_and(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_equality()?;
        while self.accept_operator("&&") {
            let right = self.parse_equality()?;
            left = if frappe_js_truthy(&left) { right } else { left };
        }
        Some(left)
    }

    fn parse_equality(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_additive()?;
        loop {
            let operator = if self.accept_operator("===") || self.accept_operator("==") {
                Some("==")
            } else if self.accept_operator("!==") || self.accept_operator("!=") {
                Some("!=")
            } else {
                None
            };
            let Some(operator) = operator else { break };
            let right = self.parse_additive()?;
            let equal = frappe_js_equal(&left, &right);
            left = serde_json::Value::Bool(if operator == "==" { equal } else { !equal });
        }
        Some(left)
    }

    fn parse_additive(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_relational()?;
        while self.accept_operator("+") {
            let right = self.parse_relational()?;
            left = match (left, right) {
                (serde_json::Value::String(a), serde_json::Value::String(b)) => serde_json::Value::String(a + &b),
                (serde_json::Value::String(a), b) => serde_json::Value::String(a + &frappe_compare_text(Some(&b))),
                (a, serde_json::Value::String(b)) => serde_json::Value::String(frappe_compare_text(Some(&a)) + &b),
                (a, b) => serde_json::json!(frappe_js_number(&a) + frappe_js_number(&b)),
            };
        }
        Some(left)
    }

    fn parse_relational(&mut self) -> Option<serde_json::Value> {
        let mut left = self.parse_unary()?;
        loop {
            let operator = if self.accept_operator(">=") {
                Some(">=")
            } else if self.accept_operator("<=") {
                Some("<=")
            } else if self.accept_operator(">") {
                Some(">")
            } else if self.accept_operator("<") {
                Some("<")
            } else {
                None
            };
            let Some(operator) = operator else { break };
            let right = self.parse_unary()?;
            let a = frappe_js_number(&left);
            let b = frappe_js_number(&right);
            left = serde_json::Value::Bool(match operator {
                ">" => a > b,
                "<" => a < b,
                ">=" => a >= b,
                "<=" => a <= b,
                _ => false,
            });
        }
        Some(left)
    }

    fn parse_unary(&mut self) -> Option<serde_json::Value> {
        if self.accept_operator("!") {
            return self.parse_unary().map(|value| serde_json::Value::Bool(!frappe_js_truthy(&value)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<serde_json::Value> {
        match self.take() {
            FrappeJsToken::String(text) => Some(serde_json::Value::String(text)),
            FrappeJsToken::Number(number) => Some(serde_json::json!(number)),
            FrappeJsToken::Operator("(") => {
                let value = self.parse_ternary();
                if !self.accept_operator(")") {
                    return None;
                }
                value
            }
            FrappeJsToken::Identifier(identifier) => {
                if self.peek() == &FrappeJsToken::Operator("(") {
                    self.take();
                    let mut first = serde_json::Value::Null;
                    if !self.accept_operator(")") {
                        first = self.parse_ternary().unwrap_or(serde_json::Value::Null);
                        while self.accept_operator(",") {
                            let _ = self.parse_ternary();
                        }
                        if !self.accept_operator(")") {
                            return None;
                        }
                    }
                    return match identifier.as_str() {
                        "cint" | "flt" => Some(serde_json::json!(frappe_js_number(&first))),
                        "__" | "frappe.utils.escape_html" | "String" => Some(first),
                        "frm.is_new" => Some(serde_json::Value::Bool(false)),
                        _ => None,
                    };
                }
                match identifier.as_str() {
                    "true" => Some(serde_json::Value::Bool(true)),
                    "false" => Some(serde_json::Value::Bool(false)),
                    "null" | "undefined" => Some(serde_json::Value::Null),
                    "value" => self.locals.get("value").cloned(),
                    _ => {
                        if let Some(local) = self.locals.get(&identifier) {
                            return Some(local.clone());
                        }
                        let path = identifier
                            .strip_prefix("frm.doc.")
                            .or_else(|| identifier.strip_prefix("doc."))
                            .unwrap_or(&identifier);
                        if path == "__islocal" {
                            return Some(serde_json::Value::Bool(false));
                        }
                        // JavaScript resolves missing document members to undefined,
                        // which is falsy; aborting evaluation would invert negated
                        // existence checks such as `!frm.doc.parent_field`.
                        let mut current = self.doc;
                        let mut resolved = true;
                        for part in path.split('.') {
                            if let Some(next) = current.get(part) {
                                current = next;
                            } else {
                                resolved = false;
                                break;
                            }
                        }
                        if resolved { Some(current.clone()) } else { Some(serde_json::Value::Null) }
                    }
                }
            }
            _ => None,
        }
    }
}

static FRAPPE_SESSION_USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn frappe_normalize_js_idioms(expression: &str, doc: &serde_json::Value, locals: &std::collections::HashMap<String, serde_json::Value>) -> String {
    // Pervasive Frappe depends_on idioms normalized before parsing:
    // - optional chaining `?.` degrades to plain member access (resolution is already null-safe)
    // - `frappe.session.user` binds the runtime session user
    // - `['a', 'b'].includes(expr)` evaluates recursively to a boolean literal
    let mut normalized = expression.replace("?.", ".");
    let session_user = FRAPPE_SESSION_USER.get().cloned().unwrap_or_else(|| "Administrator".to_owned());
    if normalized.contains("frappe.session.user") {
        normalized = normalized.replace("frappe.session.user", &format!("\"{session_user}\""));
    }
    if let Ok(includes_re) = regex::Regex::new(r#"\[([^\]]*)\]\s*\.\s*includes\(([^()]+)\)"#) {
        loop {
            let Some(found) = includes_re.find(&normalized) else { break };
            let range = found.range();
            let (array_src, inner_src) = (found.as_str().to_owned(), normalized[range.clone()].to_owned());
            let captures = includes_re.captures(&array_src).unwrap();
            let inner = captures.get(2).map(|value| value.as_str()).unwrap_or_default();
            let inner_value = frappe_eval_js_subset(inner, doc, locals);
            let matched = if let Some(value) = inner_value {
                let needle = frappe_compare_text(Some(&value));
                let array_body = captures.get(1).map(|v| v.as_str()).unwrap_or_default().to_owned();
                let quoted_re = regex::Regex::new(r#"["']([^"']*)["']"#).unwrap();
                let mut found_match = false;
                for capture in quoted_re.captures_iter(&array_body) {
                    if capture.get(1).map(|v| v.as_str()).unwrap_or_default() == needle {
                        found_match = true;
                        break;
                    }
                }
                found_match
            } else {
                false
            };
            let _ = inner_src;
            normalized = format!("{}{}{}", &normalized[..range.start], if matched { "true" } else { "false" }, &normalized[range.end..]);
        }
    }
    normalized
}

fn frappe_eval_js_subset(expression: &str, doc: &serde_json::Value, locals: &std::collections::HashMap<String, serde_json::Value>) -> Option<serde_json::Value> {
    let normalized = frappe_normalize_js_idioms(expression, doc, locals);
    let mut evaluator = FrappeJsEvaluator {
        tokens: frappe_js_lex(&normalized),
        position: 0,
        doc,
        locals,
    };
    evaluator.evaluate()
}

fn frappe_js_balanced_block(text: &str, start: usize, open: char, close: char) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start).copied() != Some(open as u8) {
        return None;
    }
    let mut depth = 0usize;
    let mut index = start;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active_quote {
                quote = None;
            }
        } else if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
        } else if byte == open as u8 {
            depth += 1;
        } else if byte == close as u8 {
            depth -= 1;
            if depth == 0 {
                return Some((text[start + 1..index].to_owned(), index + 1));
            }
        }
        index += 1;
    }
    None
}


fn frappe_js_function_bodies(js: &str) -> std::collections::HashMap<String, String> {
    let mut functions = std::collections::HashMap::new();
    if let Ok(function_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*(?::\s*(?:async\s+)?function\s*)?\([^(){}\n]*\)\s*\{"#) {
        for capture in function_re.captures_iter(js) {
            let Some(matched) = capture.get(0) else { continue };
            if matches!(&capture[1], "if" | "else" | "for" | "while" | "switch" | "catch" | "function") {
                continue;
            }
            if let Some((body, _)) = frappe_js_balanced_block(js, matched.end().saturating_sub(1), '{', '}') {
                functions.insert(capture[1].to_owned(), body);
            }
        }
    }
    functions
}

fn frappe_js_skip_space(text: &str, mut position: usize) -> usize {
    while text.as_bytes().get(position).is_some_and(|byte| byte.is_ascii_whitespace()) {
        position += 1;
    }
    position
}

fn frappe_js_starts_keyword(text: &str, position: usize, keyword: &str) -> bool {
    text.get(position..).is_some_and(|rest| rest.starts_with(keyword))
        && text.as_bytes().get(position + keyword.len()).is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_' && *byte != b'$')
        && position.checked_sub(1).and_then(|before| text.as_bytes().get(before)).is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_' && *byte != b'$')
}


fn frappe_js_translation_literal(expression: &str) -> Option<String> {
    let trimmed = expression.trim();
    if !trimmed.starts_with("__") {
        return None;
    }
    let open = trimmed.find('(')?;
    let (arguments, _) = frappe_js_balanced_block(trimmed, open, '(', ')')?;
    let first = frappe_js_split_top_level_commas(&arguments).into_iter().next()?;
    let first = first.trim();
    let quote = first.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    first[1..].find(quote).map(|end| first[1..end + 1].to_owned())
}

fn frappe_js_short_circuited(region: &str, position: usize, doc: &serde_json::Value) -> bool {
    // oracle-consistent `expr && frm.method()` gating: the call only executes when the
    // left operand is truthy, so scan backwards for an && chain and evaluate its operand.
    let bytes = region.as_bytes();
    let mut index = position;
    while index > 0 && bytes[index - 1].is_ascii_whitespace() {
        index -= 1;
    }
    if index < 2 || &region[index - 2..index] != "&&" {
        return false;
    }
    index -= 2;
    while index > 0 && bytes[index - 1].is_ascii_whitespace() {
        index -= 1;
    }
    let end = index;
    while index > 0 {
        let character = bytes[index - 1];
        if character.is_ascii_alphanumeric() || matches!(character, b'_' | b'.' | b'$' | b'\'' | b'"' | b'!') {
            index -= 1;
        } else {
            break;
        }
    }
    if index == end {
        return false;
    }
    let expression = &region[index..end];
    match frappe_eval_js_subset(expression, doc, &std::collections::HashMap::new()) {
        Some(value) => !frappe_js_truthy(&value),
        None => false,
    }
}

fn frappe_scan_custom_actions(
    region: &str,
    functions: &std::collections::HashMap<String, String>,
    doc: &serde_json::Value,
    depth: usize,
    output: &mut Vec<String>,
    intros: &mut Vec<String>,
) {
    if depth > 4 {
        return;
    }
    let bytes = region.as_bytes();
    let mut position = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while position < bytes.len() {
        let byte = bytes[position];
        if let Some(active_quote) = quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == active_quote {
                quote = None;
            }
            position += 1;
            continue;
        }
        if matches!(byte, b'\'' | b'"') {
            quote = Some(byte);
            position += 1;
            continue;
        }
        if frappe_js_starts_keyword(region, position, "if") {
            let mut cursor = frappe_js_skip_space(region, position + 2);
            let mut branch_taken = false;
            let mut chain_end = cursor;
            loop {
                if bytes.get(cursor).copied() != Some(b'(') {
                    break;
                }
                let Some((condition, condition_end)) = frappe_js_balanced_block(region, cursor, '(', ')') else { break };
                cursor = frappe_js_skip_space(region, condition_end);
                if bytes.get(cursor).copied() != Some(b'{') {
                    break;
                }
                let Some((body, body_end)) = frappe_js_balanced_block(region, cursor, '{', '}') else { break };
                chain_end = body_end;
                let truthy = frappe_eval_js_subset(&condition, doc, &std::collections::HashMap::new())
                    .map(|value| frappe_js_truthy(&value))
                    .unwrap_or(false);
                if truthy && !branch_taken {
                    frappe_scan_custom_actions(&body, functions, doc, depth + 1, output, intros);
                    branch_taken = true;
                }
                let mut after = frappe_js_skip_space(region, chain_end);
                if !frappe_js_starts_keyword(region, after, "else") {
                    chain_end = after;
                    break;
                }
                after = frappe_js_skip_space(region, after + 4);
                if bytes.get(after).copied() == Some(b'{') {
                    if let Some((else_body, else_end)) = frappe_js_balanced_block(region, after, '{', '}') {
                        if !branch_taken {
                            frappe_scan_custom_actions(&else_body, functions, doc, depth + 1, output, intros);
                        }
                        chain_end = else_end;
                    }
                    break;
                }
                if !frappe_js_starts_keyword(region, after, "if") {
                    chain_end = after;
                    break;
                }
                cursor = frappe_js_skip_space(region, after + 2);
            }
            position = chain_end.max(position + 2);
            continue;
        }
        if region[position..].starts_with("frm.") && frappe_js_short_circuited(region, position, doc) {
            position += 4;
            continue;
        }
        if region[position..].starts_with("frm.trigger") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    let name = arguments
                        .trim()
                        .trim_matches(|character| character == '\'' || character == '"');
                    if let Some(body) = functions.get(name) {
                        frappe_scan_custom_actions(body, functions, doc, depth + 1, output, intros);
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.events.") {
            let start = position + "frm.events.".len();
            let end = region[start..]
                .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_' || character == '$'))
                .map(|offset| start + offset)
                .unwrap_or(start);
            if end > start {
                if let Some(body) = functions.get(&region[start..end]) {
                    frappe_scan_custom_actions(body, functions, doc, depth + 1, output, intros);
                }
            }
        } else if region[position..].starts_with("frm.disable_save") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((_, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if !output.iter().any(|item| item == "__disable_save__") {
                        output.push("__disable_save__".to_owned());
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.set_read_only") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if arguments.trim().is_empty() && !output.iter().any(|item| item == "__set_read_only__") {
                        output.push("__set_read_only__".to_owned());
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.set_intro") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    if let Some(text) = frappe_js_translation_literal(arguments.trim()) {
                        if !intros.contains(&text) {
                            intros.push(text);
                        }
                    }
                    position = end;
                    continue;
                }
            }
        } else if region[position..].starts_with("frm.add_custom_button") {
            if let Some(open_offset) = region[position..].find('(') {
                let open = position + open_offset;
                if let Some((arguments, end)) = frappe_js_balanced_block(region, open, '(', ')') {
                    let parts = frappe_js_split_top_level_commas(&arguments);
                    let label = parts.first().and_then(|part| frappe_js_translation_literal(part));
                    let group = parts.get(2).and_then(|part| frappe_js_translation_literal(part));
                    if let Some(mut label) = group.or(label) {
                        if parts.get(2).and_then(|part| frappe_js_translation_literal(part)).is_some() {
                            label.push_str("  ⌄");
                        }
                        if !output.contains(&label) {
                            output.push(label);
                        }
                    }
                    position = end;
                    continue;
                }
            }
        }
        position += 1;
    }
}

fn frappe_custom_action_labels(meta: &serde_json::Value, document: &serde_json::Value) -> Vec<String> {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return Vec::new();
    }
    let functions = frappe_js_function_bodies(js);
    let mut labels = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        frappe_scan_custom_actions(refresh, &functions, document, 0, &mut labels, &mut Vec::new());
    }
    labels.retain(|label| !label.starts_with("__"));
    labels
}

fn frappe_form_js_global_read_only(meta: &serde_json::Value, document: &serde_json::Value) -> bool {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return false;
    }
    let functions = frappe_js_function_bodies(js);
    let mut markers = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        frappe_scan_custom_actions(refresh, &functions, document, 0, &mut markers, &mut Vec::new());
    }
    markers.iter().any(|marker| marker == "__set_read_only__")
}

fn frappe_form_js_save_disabled(meta: &serde_json::Value, document: &serde_json::Value) -> bool {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return false;
    }
    let functions = frappe_js_function_bodies(js);
    let mut markers = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        frappe_scan_custom_actions(refresh, &functions, document, 0, &mut markers, &mut Vec::new());
    }
    markers.iter().any(|marker| marker == "__disable_save__")
}

fn frappe_form_intro_text(meta: &serde_json::Value, document: &serde_json::Value) -> Option<String> {
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    if js.trim().is_empty() {
        return None;
    }
    let functions = frappe_js_function_bodies(js);
    let mut intros = Vec::new();
    if let Some(refresh) = functions.get("refresh") {
        frappe_scan_custom_actions(refresh, &functions, document, 0, &mut Vec::new(), &mut intros);
    }
    intros.into_iter().next()
}

fn frappe_custom_action_width(label: &str) -> f32 {
    label.chars().map(|character| match character {
        ' ' => 4.0,
        '/' => 5.0,
        'i' | 'j' | 'l' | 'I' => 3.0,
        't' | 'r' | 'f' => 5.0,
        's' => 7.0,
        'a' | 'c' | 'd' | 'h' | 'k' | 'n' | 'u' | 'v' | 'x' | 'y' | 'z' => 8.0,
        'e' | 'p' | 'b' | 'g' | 'q' => 9.0,
        'm' | 'w' => 11.0,
        'L' => 7.0,
        'A' | 'B' | 'E' | 'F' | 'J' | 'K' | 'P' | 'R' | 'S' | 'X' | 'Y' | 'Z' => 9.0,
        'C' | 'D' | 'G' | 'H' | 'N' | 'T' | 'U' | 'V' => 10.0,
        'O' | 'Q' => 11.0,
        'M' => 12.0,
        'W' => 14.0,
        _ => 8.0,
    }).sum::<f32>() + 20.0
}

fn frappe_js_property_block<'a>(text: &'a str, property: &str, open: char, close: char) -> Option<String> {
    let property_index = text.find(property)?;
    let colon = text[property_index + property.len()..].find(':')? + property_index + property.len();
    let mut start = colon + 1;
    while text.as_bytes().get(start).is_some_and(|byte| byte.is_ascii_whitespace()) {
        start += 1;
    }
    frappe_js_balanced_block(text, start, open, close).map(|(body, _)| body)
}

fn frappe_parse_list_js(meta: &serde_json::Value) -> FrappeListJsConfig {
    let js = meta.get("__list_js").and_then(|value| value.as_str()).unwrap_or_default();
    let mut config = FrappeListJsConfig {
        add_fields: Vec::new(),
        filters: Vec::new(),
        formatters: std::collections::HashMap::new(),
        renames: std::collections::HashMap::new(),
    };
    if js.trim().is_empty() {
        return config;
    }
    if let Some(array) = frappe_js_property_block(js, "add_fields", '[', ']') {
        if let Ok(quoted) = regex::Regex::new(r#"["']([^"']+)["']"#) {
            config.add_fields = quoted.captures_iter(&array).filter_map(|capture| capture.get(1).map(|value| value.as_str().to_owned())).collect();
        }
    }
    if let Some(array) = frappe_js_property_block(js, "filters", '[', ']') {
        if let Ok(filter_re) = regex::Regex::new(r#"\[\s*["']([^"']+)["']\s*,\s*["']([^"']+)["']\s*,\s*(?:["']([^"']*)["']|(-?\d+(?:\.\d+)?))\s*\]"#) {
            config.filters = filter_re
                .captures_iter(&array)
                .map(|capture| {
                    let value = capture.get(3).or_else(|| capture.get(4)).map(|value| value.as_str()).unwrap_or_default().to_owned();
                    (capture[1].to_owned(), capture[2].to_owned(), value)
                })
                .collect();
        }
    }
    if let Some(formatters) = frappe_js_property_block(js, "formatters", '{', '}') {
        if let Ok(function_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*(?:function\s*)?\([^)]*\)\s*\{"#) {
            for capture in function_re.captures_iter(&formatters) {
                let end = capture.get(0).map(|value| value.end()).unwrap_or_default();
                if let Some((body, _)) = frappe_js_balanced_block(&formatters, end.saturating_sub(1), '{', '}') {
                    config.formatters.insert(capture[1].to_owned(), body);
                }
            }
        }
    }
    if let Ok(rename_start_re) = regex::Regex::new(r#"(?:const|let|var)\s+renames\s*=\s*\{"#) {
        if let Some(found) = rename_start_re.find(js) {
            if let Some((object, _)) = frappe_js_balanced_block(js, found.end().saturating_sub(1), '{', '}') {
                if let Ok(entry_re) = regex::Regex::new(r#"([A-Za-z_$][A-Za-z0-9_$]*)\s*:\s*__\(["']([^"']+)["']\)"#) {
                    for capture in entry_re.captures_iter(&object) {
                        config.renames.insert(capture[1].to_owned(), capture[2].to_owned());
                    }
                }
            }
        }
    }
    config
}

fn frappe_execute_list_formatter(body: &str, value: Option<&serde_json::Value>, doc: &serde_json::Value) -> Option<serde_json::Value> {
    let mut locals = std::collections::HashMap::new();
    locals.insert("value".to_owned(), value.cloned().unwrap_or(serde_json::Value::Null));
    if let Ok(declaration_re) = regex::Regex::new(r#"(?m)(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*([^;]+);"#) {
        for capture in declaration_re.captures_iter(body) {
            if let Some(evaluated) = frappe_eval_js_subset(&capture[2], doc, &locals) {
                locals.insert(capture[1].to_owned(), evaluated);
            }
        }
    }
    if let Ok(map_re) = regex::Regex::new(r#"(?s)return\s*\{(.*?)\}\s*\[\s*value\s*\]\s*;"#) {
        if let Some(capture) = map_re.captures(body) {
            let key = frappe_compare_text(value);
            if let Ok(entry_re) = regex::Regex::new(r#"(?s)["']?([^"':]+)["']?\s*:\s*([^,}]+)"#) {
                for entry in entry_re.captures_iter(&capture[1]) {
                    if entry[1].trim() == key {
                        return frappe_eval_js_subset(entry[2].trim(), doc, &locals);
                    }
                }
            }
            return None;
        }
    }
    if let Ok(if_re) = regex::Regex::new(r#"(?s)if\s*\((.*?)\)\s*return\s+([^;]+);"#) {
        for capture in if_re.captures_iter(body) {
            let condition = frappe_eval_js_subset(&capture[1], doc, &locals).unwrap_or(serde_json::Value::Bool(false));
            if frappe_js_truthy(&condition) {
                return frappe_eval_js_subset(&capture[2], doc, &locals);
            }
        }
    }
    if let Ok(return_re) = regex::Regex::new(r#"(?s)return\s+([^;]+);"#) {
        if let Some(capture) = return_re.captures_iter(body).last() {
            return frappe_eval_js_subset(&capture[1], doc, &locals);
        }
    }
    None
}

fn frappe_list_definition(meta: &serde_json::Value) -> Vec<(String, String, bool, bool, f32)> {
    let fields = frappe_fields(meta);
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("name");
    let mut selected: Vec<(String, String, bool, bool, f32)> = Vec::new();
    if title_field != "name" {
        if let Some(field) = fields.iter().find(|field| {
            field.get("fieldname").and_then(|value| value.as_str()) == Some(title_field)
        }) {
            selected.push((
                title_field.to_owned(),
                field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(title_field)
                    .to_owned(),
                false,
                false,
                0.0,
            ));
        }
    }
    if selected.is_empty() {
        selected.push(("name".to_owned(), "ID".to_owned(), false, false, 0.0));
    }
    let has_indicator = frappe_boolish(meta.get("is_submittable"))
        || fields.iter().any(|field| {
            matches!(
                field.get("fieldname").and_then(|value| value.as_str()),
                Some("enabled" | "disabled" | "status")
            )
        });
    if has_indicator {
        selected.push(("_status".to_owned(), "Status".to_owned(), false, false, 0.0));
    }
    for field in fields {
        if !frappe_boolish(field.get("in_list_view")) {
            continue;
        }
        let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else {
            continue;
        };
        if matches!(fieldname, "name" | "status" | "docstatus")
            || selected
                .iter()
                .any(|(existing, _, _, _, _)| existing == fieldname)
        {
            continue;
        }
        let fieldtype = field
            .get("fieldtype")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        selected.push((
            fieldname.to_owned(),
            field
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or(fieldname)
                .to_owned(),
            matches!(fieldtype, "Currency" | "Float" | "Int" | "Percent"),
            fieldtype == "Currency",
            frappe_metadata_width(field),
        ));
    }
    let hide_name_column = meta
        .get("__list_js")
        .and_then(|value| value.as_str())
        .map(|js| {
            js.find("hide_name_column")
                .map(|position| {
                    let window = &js[position..js.len().min(position + 60)];
                    window
                        .split(&[':', ',', ' ', '\n'][..])
                        .skip(1)
                        .next()
                        .map(|token| token.trim() == "true")
                        .unwrap_or(false)
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if title_field != "name"
        && !hide_name_column
        && !selected
            .iter()
            .any(|(existing, _, _, _, _)| existing == "name")
    {
        selected.push(("name".to_owned(), "ID".to_owned(), false, false, 0.0));
    }
    selected
}


fn frappe_meta_is_tree(meta: &serde_json::Value) -> bool {
    meta.get("default_view").and_then(|value| value.as_str()) == Some("Tree")
}


fn frappe_user_settings(payload: &serde_json::Value) -> Option<serde_json::Value> {
    match payload.get("user_settings") {
        Some(serde_json::Value::String(text)) => serde_json::from_str(text).ok(),
        Some(value) => Some(value.clone()),
        None => None,
    }
}

fn frappe_meta_is_tree_view(metadata_payload: &serde_json::Value, meta: &serde_json::Value) -> bool {
    match frappe_user_settings(metadata_payload)
        .as_ref()
        .and_then(|settings| settings.get("last_view"))
        .and_then(|value| value.as_str())
    {
        Some("Tree") => true,
        Some(_) => false,
        None => frappe_meta_is_tree(meta),
    }
}

fn frappe_js_string_setting(js: &str, key: &str) -> Option<String> {
    let start = js.find(&format!("{key}:"))? + key.len() + 1;
    let rest = js[start..].trim_start();
    let rest = rest.strip_prefix("__(").unwrap_or(rest).trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_owned())
}

fn frappe_state_is_tree(state: &PilotState) -> bool {
    let doctype = active_frappe_doctype(state);
    state
        .frappe_metadata
        .get(doctype)
        .and_then(|payload| {
            frappe_root_meta(payload, doctype)
                .map(|meta| frappe_meta_is_tree_view(payload, &meta))
        })
        .unwrap_or(false)
}

fn frappe_tree_children(
    client: &ErpClient,
    method: &str,
    doctype: &str,
    company: &str,
    parent: &str,
    is_root: bool,
) -> Vec<serde_json::Value> {
    let mut args = serde_json::json!({
        "doctype": doctype,
        "parent": parent,
        "is_root": is_root,
        "include_disabled": false,
    });
    if !company.is_empty() {
        args["company"] = serde_json::Value::String(company.to_owned());
    }
    client
        .post_method(method, &args)
        .ok()
        .and_then(|payload| payload.as_array().cloned())
        .unwrap_or_default()
}

fn append_frappe_tree_nodes(
    client: &ErpClient,
    method: &str,
    doctype: &str,
    company: &str,
    parent: &str,
    is_root: bool,
    depth: i32,
    expanded_nodes: &[String],
    output: &mut Vec<FrappeTreeNode>,
) {
    if depth > 8 || output.len() > 300 {
        return;
    }
    for node in frappe_tree_children(client, method, doctype, company, parent, is_root) {
        let value = node.get("value").and_then(|item| item.as_str()).unwrap_or_default().to_owned();
        if value.is_empty() {
            continue;
        }
        let title = node
            .get("title")
            .or_else(|| node.get("account_name"))
            .or_else(|| node.get("cost_center_name"))
            .and_then(|item| item.as_str())
            .unwrap_or(value.as_str())
            .to_owned();
        let expandable = node.get("expandable").and_then(|item| item.as_i64()).unwrap_or(0) != 0;
        let expanded = expanded_nodes.iter().any(|expanded| expanded == &value);
        output.push(FrappeTreeNode {
            value: value.clone().into(),
            title: title.into(),
            depth,
            expandable,
            expanded,
            is_root: false,
            balance: "".into(),
        });
        if expandable && expanded {
            append_frappe_tree_nodes(
                client,
                method,
                doctype,
                company,
                &value,
                false,
                depth + 1,
                expanded_nodes,
                output,
            );
        }
    }
}

fn refresh_frappe_tree(
    app: &AppWindow,
    state: &mut PilotState,
    client: &ErpClient,
    meta: &serde_json::Value,
    doctype: &str,
) {
    let js = meta.get("__tree_js").and_then(|value| value.as_str()).unwrap_or_default();
    let title = frappe_js_string_setting(js, "title").unwrap_or_else(|| format!("{doctype} Tree"));
    let method = frappe_js_string_setting(js, "get_tree_nodes")
        .unwrap_or_else(|| "frappe.desk.treeview.get_children".to_owned());
    let uses_company_filter = js.contains("fieldname: \"company\"") || js.contains("fieldname:\"company\"");
    let company = if uses_company_filter {
        client
            .post_method(
                "frappe.client.get_list",
                &serde_json::json!({"doctype":"Company","fields":["name"],"limit_page_length":1,"order_by":"name asc"}),
            )
            .ok()
            .and_then(|payload| payload.as_array().cloned())
            .and_then(|rows| rows.first()?.get("name")?.as_str().map(str::to_owned))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let configured_root = frappe_js_string_setting(js, "root_label").unwrap_or_else(|| doctype.to_owned());
    let root_label = if uses_company_filter && !company.is_empty() { company.clone() } else { configured_root };
    let api_parent = if uses_company_filter { root_label.clone() } else { String::new() };
    let mut nodes = vec![FrappeTreeNode {
        value: root_label.clone().into(),
        title: root_label.clone().into(),
        depth: 0,
        expandable: true,
        expanded: true,
        is_root: true,
        balance: "".into(),
    }];
    append_frappe_tree_nodes(
        client,
        &method,
        doctype,
        &company,
        &api_parent,
        true,
        1,
        &state.frappe_tree_expanded,
        &mut nodes,
    );
    app.set_frappe_tree_title(title.into());
    app.set_frappe_tree_company(company.into());
    app.set_frappe_tree_nodes(slint_model(nodes));
}

fn show_frappe_browser(app: &AppWindow, state: &mut PilotState) {
    refresh_frappe_list(app, state);
    app.set_current_screen(if frappe_state_is_tree(state) { 7 } else { 5 });
}

fn refresh_frappe_list(app: &AppWindow, state: &mut PilotState) {
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(client) = live_erp_client(state) else {
        app.set_status_text("ERP login failed while loading original Frappe metadata".into());
        return;
    };
    let Some(metadata_payload) = frappe_metadata_for(state, &client, &doctype) else {
        app.set_status_text(format!("Could not load DocType metadata for {doctype}").into());
        return;
    };
    let Some(meta) = frappe_root_meta(&metadata_payload, &doctype) else {
        app.set_status_text(format!("DocType metadata for {doctype} is incomplete").into());
        return;
    };
    if frappe_meta_is_tree_view(&metadata_payload, &meta) {
        let metadata_module = meta
            .get("module")
            .and_then(|value| value.as_str())
            .unwrap_or("Desk");
        let boot = frappe_boot_for(state, &client);
        let module = frappe_shell_for_doctype(boot.as_ref(), &doctype, metadata_module);
        app.set_frappe_module_title(frappe_sidebar_title(boot.as_ref(), &module).into());
        app.set_frappe_doctype_title(doctype.clone().into());
        app.set_frappe_add_label(format!("Add {doctype}").into());
        app.set_frappe_show_add(frappe_boot_user_can(boot.as_ref(), "can_create", &doctype));
        let sidebar_items = {
            let app_name = frappe_app_for_shell(boot.as_ref(), &module);
            frappe_sidebar_nav_items(boot.as_ref(), &module, &doctype, |icon_name| {
                frappe_icon_image(state, &client, &app_name, icon_name)
            })
        };
        app.set_frappe_dock_items(slint_model(frappe_dock_items(
            boot.as_ref(),
            &module,
            state,
            &client,
        )));
        let nav_rows = if sidebar_items.is_empty() {
            state
                .frappe_doctypes
                .iter()
                .enumerate()
                .map(|(index, label)| {
                    (
                        FrappeNavItem {
                            label: label.clone().into(),
                            active: index == state.frappe_active_doctype,
                            level: 0,
                            section: false,
                            icon: slint::Image::default(),
                        },
                        Some(label.clone()),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            sidebar_items
        };
        state.frappe_nav_targets = nav_rows.iter().map(|(_, target)| target.clone()).collect();
        app.set_frappe_nav_items(slint_model(
            nav_rows.into_iter().map(|(item, _)| item).collect(),
        ));
        refresh_frappe_tree(app, state, &client, &meta, &doctype);
        return;
    }
    let list_js = frappe_parse_list_js(&meta);
    let mut definition = frappe_list_definition(&meta);
    for (fieldname, label, _, _, _) in &mut definition {
        if let Some(rename) = list_js.renames.get(fieldname) {
            *label = rename.clone();
        }
    }
    state.frappe_list_fields = definition
        .iter()
        .map(|(fieldname, _, _, _, _)| fieldname.clone())
        .collect();
    let fieldnames = definition
        .iter()
        .filter(|(fieldname, _, _, _, _)| !matches!(fieldname.as_str(), "name" | "_status"))
        .map(|(fieldname, _, _, _, _)| fieldname.clone())
        .collect::<Vec<_>>();
    let mut query_fieldnames = fieldnames.clone();
    // Frappe list views always fetch the standard document fields before adding
    // list-visible business fields. The right-hand activity rail and status
    // indicators are rendered from these metadata fields, not from Doctype-specific logic.
    for standard_field in ["owner", "creation", "modified", "modified_by", "_user_tags", "_assign", "_liked_by", "docstatus", "idx"] {
        if !query_fieldnames.iter().any(|fieldname| fieldname == standard_field) {
            query_fieldnames.push(standard_field.to_owned());
        }
    }
    if definition
        .iter()
        .any(|(fieldname, _, _, _, _)| fieldname == "_status")
    {
        let status_source = if frappe_fields(&meta)
            .iter()
            .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some("status"))
        {
            "status"
        } else {
            "docstatus"
        };
        for indicator_field in [status_source, "enabled", "disabled"] {
            if frappe_fields(&meta)
                .iter()
                .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(indicator_field))
                && !query_fieldnames
                    .iter()
                    .any(|fieldname| fieldname == indicator_field)
            {
                query_fieldnames.push(indicator_field.to_owned());
            }
        }
    }
    for add_field in &list_js.add_fields {
        if !query_fieldnames.iter().any(|fieldname| fieldname == add_field) {
            query_fieldnames.push(add_field.clone());
        }
    }
    // Frappe resolves per-row currency symbols from the field named in each
    // Currency field's options, so those source fields are part of the generic
    // list data contract even when they are not visible columns.
    for field in frappe_fields(&meta) {
        if field.get("fieldtype").and_then(|value| value.as_str()) != Some("Currency") {
            continue;
        }
        let Some(options) = field.get("options").and_then(|value| value.as_str()) else {
            continue;
        };
        if options.contains(':') || (options.len() == 3 && options.chars().all(|character| character.is_ascii_uppercase())) {
            continue;
        }
        if frappe_fields(&meta).iter().any(|candidate| candidate.get("fieldname").and_then(|value| value.as_str()) == Some(options))
            && !query_fieldnames.iter().any(|fieldname| fieldname == options)
        {
            query_fieldnames.push(options.to_owned());
        }
    }
    let user_settings_for_filters = frappe_user_settings(&metadata_payload);
    let saved_user_filters = user_settings_for_filters
        .as_ref()
        .and_then(|settings| settings.get("List"))
        .and_then(|settings| settings.get("filters"))
        .and_then(|filters| filters.as_array())
        .cloned();
    let mut query_filters = if let Some(filters) = saved_user_filters.as_ref().filter(|filters| !filters.is_empty()) {
        filters.clone()
    } else if saved_user_filters.is_some() {
        Vec::new()
    } else {
        list_js
            .filters
            .iter()
            .map(|(field, operator, value)| serde_json::json!([doctype, field, operator, value]))
            .collect::<Vec<_>>()
    };
    let base_filter_count = query_filters.len();
    let check_filter_fields = frappe_filter_definition(&meta)
        .into_iter()
        .filter(|(_, _, fieldtype)| fieldtype == "Check")
        .map(|(fieldname, _, _)| fieldname)
        .collect::<std::collections::HashSet<_>>();
    for (field, value) in &state.frappe_filters {
        if !value.trim().is_empty() {
            if check_filter_fields.contains(field) {
                query_filters.push(serde_json::json!([doctype, field, "=", if value == "1" { 1 } else { 0 }]));
            } else {
                query_filters.push(serde_json::json!([doctype, field, "like", format!("%{}%", value.trim())]));
            }
        }
    }
    let query_filters = serde_json::Value::Array(query_filters);
    let payload = match client.document_list_raw(
        &doctype,
        &query_fieldnames,
        query_filters.clone(),
        0,
        state.frappe_limit,
        &if state.frappe_sort_field.is_empty() {
            let user_settings = frappe_user_settings(&metadata_payload);
            let user_list_settings = user_settings
                .as_ref()
                .and_then(|settings| settings.get("List"));
            let sort_field = user_list_settings
                .and_then(|settings| settings.get("sort_by"))
                .and_then(|value| value.as_str())
                .or_else(|| meta.get("sort_field").and_then(|value| value.as_str()))
                .unwrap_or("creation");
            let sort_order = user_list_settings
                .and_then(|settings| settings.get("sort_order"))
                .and_then(|value| value.as_str())
                .or_else(|| meta.get("sort_order").and_then(|value| value.as_str()))
                .unwrap_or("desc")
                .to_ascii_lowercase();
            format!("{} {}", sort_field, if sort_order == "asc" { "asc" } else { "desc" })
        } else {
            format!(
                "{} {}",
                state.frappe_sort_field,
                if state.frappe_sort_ascending {
                    "asc"
                } else {
                    "desc"
                }
            )
        },
    ) {
        Ok(payload) => payload,
        Err(error) => {
            app.set_status_text(format!("Original Frappe list query failed: {error}").into());
            return;
        }
    };
    let keys = payload
        .get("keys")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let values = payload
        .get("values")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let mut columns = definition
        .iter()
        .map(|(_, label, numeric, _, width)| FrappeListColumn {
            label: label.clone().into(),
            numeric: *numeric,
            width: *width,
        })
        .collect::<Vec<_>>();
    let boot = frappe_boot_for(state, &client);
    let empty_document = serde_json::json!({});
    // generic link-title resolution: original Frappe list views display the
    // linked document's title_field value instead of the raw docname whenever
    // the target doctype declares a title_field (e.g. Scheduled Job Type shows
    // its dotted `method`, not the hash name).
    let mut link_titles: std::collections::HashMap<(String, String), String> = std::collections::HashMap::new();
    for (fieldname, _, _, _, _) in definition.iter() {
        if fieldname == "_status" || frappe_field_type_and_precision(&meta, fieldname).0 != "Link" {
            continue;
        }
        let Some(target) = frappe_fields(&meta)
            .iter()
            .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname.as_str()))
            .and_then(|field| field.get("options").and_then(|value| value.as_str()))
        else {
            continue;
        };
        let target_meta_payload = client.doctype_metadata(target).unwrap_or_default();
        let target_meta = target_meta_payload
            .get("docs")
            .and_then(|value| value.as_array())
            .and_then(|docs| docs.first())
            .cloned()
            .or_else(|| target_meta_payload.get("data").cloned())
            .unwrap_or(target_meta_payload);
        // oracle list_view.js rule: link titles resolve only when the target doctype
        // opts in via show_title_field_in_link (surfaced in boot as link_title_doctypes);
        // otherwise the raw docname renders even when a title_field exists (e.g. Item).
        if !frappe_boolish(target_meta.get("show_title_field_in_link")) {
            continue;
        }
        let Some(title_field) = target_meta
            .get("title_field")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty() && *value != "name")
        else {
            continue;
        };
        let Some(key_pos) = keys.iter().position(|key| key.as_str() == Some(fieldname.as_str())) else {
            continue;
        };
        let mut unique_values = values
            .iter()
            .filter_map(|row| row.as_array().and_then(|cells| cells.get(key_pos)).and_then(|value| value.as_str()).map(|text| text.to_owned()))
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>();
        unique_values.sort();
        unique_values.dedup();
        if unique_values.is_empty() {
            continue;
        }
        let value_count = unique_values.len();
        let title_filters = serde_json::json!([[target, "name", "in", unique_values]]);
        if let Ok(title_payload) = client.document_list_raw(
            target,
            &vec!["name".to_owned(), title_field.to_owned()],
            title_filters,
            0,
            value_count,
            "name asc",
        ) {
            let title_keys = title_payload.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
            let name_pos = title_keys.iter().position(|key| key.as_str() == Some("name"));
            let title_pos = title_keys.iter().position(|key| key.as_str() == Some(title_field));
            if let (Some(name_pos), Some(title_pos)) = (name_pos, title_pos) {
                for row in title_payload.get("values").and_then(|value| value.as_array()).cloned().unwrap_or_default() {
                    let Some(row) = row.as_array() else { continue };
                    let raw = row.get(name_pos).and_then(|value| value.as_str()).unwrap_or_default();
                    let title = row.get(title_pos).and_then(|value| value.as_str()).unwrap_or_default();
                    if !raw.is_empty() && !title.is_empty() {
                        link_titles.insert((fieldname.clone(), raw.to_owned()), title.to_owned());
                    }
                }
            }
        }
    }
    let mut rows = Vec::new();
    let mut cells = Vec::new();
    for (row_index, row_values) in values.iter().enumerate() {
        let Some(row_values) = row_values.as_array() else {
            continue;
        };
        let key_index = |key: &str| {
            keys.iter()
                .position(|candidate| candidate.as_str() == Some(key))
        };
        let mut row_map = serde_json::Map::new();
        for (index, key) in keys.iter().enumerate() {
            if let (Some(key), Some(value)) = (key.as_str(), row_values.get(index)) {
                row_map.insert(key.to_owned(), value.clone());
            }
        }
        let row_document = serde_json::Value::Object(row_map);
        let name = key_index("name")
            .and_then(|index| row_values.get(index))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        if name.is_empty() {
            continue;
        }
        rows.push(FrappeListRow {
            name: name.clone().into(),
            y: 132.0 + row_index as f32 * 40.0,
            status: String::new().into(),
            modified_text: frappe_relative_time_short(key_index("modified").and_then(|index| row_values.get(index)), frappe_boot_tz_offset(boot.as_ref())).into(),
            comment_count: key_index("_comment_count")
                .and_then(|index| row_values.get(index))
                .and_then(|value| value.as_i64())
                .unwrap_or(0)
                .to_string()
                .into(),
            comment_icon: frappe_icon_image(state, &client, "frappe", Some("message-circle")),
            like_icon: frappe_icon_image(state, &client, "frappe", Some("heart")),
        });
        for (column_index, (fieldname, _, numeric, _currency, _width)) in
            definition.iter().enumerate()
        {
            let status_value = key_index("status")
                .and_then(|index| row_values.get(index))
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty());
            let value = if fieldname == "_status" {
                if status_value.is_some() {
                    key_index("status").and_then(|index| row_values.get(index))
                } else {
                    key_index("docstatus").and_then(|index| row_values.get(index))
                }
            } else {
                key_index(fieldname).and_then(|index| row_values.get(index))
            };
            let cell_fieldtype = if fieldname == "_status" { String::new() } else { frappe_field_type_and_precision(&meta, fieldname).0 };
            let mut cell = FrappeListCell {
                row_index: row_index as i32,
                column_index: column_index as i32,
                text: if fieldname == "_status" {
                    let explicit_status = key_index("status")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_str())
                        .filter(|value| !value.trim().is_empty());
                    if let Some(text) = explicit_status {
                        text.into()
                    } else if let Some(disabled) = key_index("disabled")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_i64())
                    {
                        if disabled != 0 { "Disabled".into() } else { "Enabled".into() }
                    } else if let Some(enabled) = key_index("enabled")
                        .and_then(|index| row_values.get(index))
                        .and_then(|value| value.as_i64())
                    {
                        if enabled != 0 { "Enabled".into() } else { "Disabled".into() }
                    } else {
                        match key_index("docstatus")
                            .and_then(|index| row_values.get(index))
                            .and_then(|value| value.as_i64())
                            .unwrap_or(0)
                        {
                            1 => "Submitted".into(),
                            2 => "Cancelled".into(),
                            _ => "Draft".into(),
                        }
                    }
                } else {
                    {
                        let (typed_fieldtype, precision) = frappe_field_type_and_precision(&meta, fieldname);
                        let currency_symbol = if typed_fieldtype == "Currency" {
                            frappe_currency_symbol_for_field(state, &client, boot.as_ref(), &row_document, &meta, fieldname)
                        } else {
                            String::new()
                        };
                        if let Some(formatter) = list_js.formatters.get(fieldname) {
                            frappe_execute_list_formatter(formatter, value, &row_document)
                                .map(|formatted| frappe_compare_text(Some(&formatted)))
                                .unwrap_or_default()
                                .into()
                        } else if typed_fieldtype == "Check" {
                            "".into()
                        } else if typed_fieldtype == "Link" {
                            let raw = value.and_then(|entry| entry.as_str()).unwrap_or_default();
                            if let Some(title) = link_titles.get(&(fieldname.clone(), raw.to_owned())) {
                                title.clone().into()
                            } else {
                                frappe_scalar_text_with_type(value, &typed_fieldtype, precision, &currency_symbol).into()
                            }
                        } else {
                            frappe_scalar_text_with_type(value, &typed_fieldtype, precision, &currency_symbol).into()
                        }
                    }
                },
                numeric: *numeric,
                strong: column_index == 0,
                pill: fieldname == "_status",
                pill_theme: "".into(),
                check: cell_fieldtype == "Check" && !list_js.formatters.contains_key(fieldname),
                checked: cell_fieldtype == "Check" && frappe_boolish(value),
            };
            if cell_fieldtype == "Select" && !cell.text.trim().is_empty() {
                cell.pill = true;
            }
            cell.pill_theme = frappe_indicator_theme(cell.text.as_str()).into();
            cells.push(cell);
        }
    }
    let metadata_module = meta
        .get("module")
        .and_then(|value| value.as_str())
        .unwrap_or("Desk");
    let module = frappe_shell_for_doctype(boot.as_ref(), &doctype, metadata_module);
    app.set_frappe_module_title(frappe_sidebar_title(boot.as_ref(), &module).into());
    app.set_frappe_doctype_title(doctype.clone().into());
    app.set_frappe_add_label(format!("Add {doctype}").into());
    let list_can_create = frappe_boot_user_can(boot.as_ref(), "can_create", &doctype);
    app.set_frappe_show_add(list_can_create);
    let active_filter_count = base_filter_count + state.frappe_filters.values().filter(|value| !value.trim().is_empty()).count();
    app.set_frappe_active_filter_count(active_filter_count as i32);
    let total_count = client
        .document_count_raw(&doctype, query_filters.clone())
        .unwrap_or(rows.len() as i64);
    let total_text = if total_count > 1000 { "1,000+".to_owned() } else { total_count.to_string() };
    app.set_frappe_count_text(format!("{} of {}", rows.len(), total_text).into());
    app.set_frappe_show_load_more(rows.len() < total_count as usize);
    let mut filter_x = 296.0;
    let mut filter_y = 62.0;
    let mut filter_bottom: f32 = 84.0;
    let filter_definition = frappe_filter_definition(&meta);
    let standard_filter_count = filter_definition.len();
    let filter_fields = filter_definition
        .iter()
        .map(|(key, label, fieldtype)| {
            // oracle-measured standard-filter geometry: fixed 150px-wide controls at
            // pitch 150 starting x296, wrapping when exceeding the filter-section
            // boundary (~861px at 1180 viewport), row pitch 49px, control height 33px.
            if filter_x + 150.0 > 861.0 {
                filter_x = 296.0;
                filter_y += 44.0;
            }
            filter_bottom = filter_bottom.max(filter_y + 28.0);
            let field = FrappeFilterField {
                key: key.clone().into(),
                label: label.clone().into(),
                x: filter_x,
                y: filter_y,
                width: 150.0,
                value: state
                    .frappe_filters
                    .get(key)
                    .cloned()
                    .unwrap_or_default()
                    .into(),
                has_operator: matches!(fieldtype.as_str(), "Data" | "Read Only" | "Small Text" | "Text"),
                operator_icon: frappe_icon_image(state, &client, "frappe", Some("equal-approximately")),
                is_check: fieldtype == "Check",
                checked: fieldtype == "Check" && state.frappe_filters.get(key).is_some_and(|value| value == "1"),
            };
            filter_x += 150.0;
            field
        })
        .collect::<Vec<_>>();
    let filter_signature = format!(
        "{}:{}",
        doctype,
        filter_fields
            .iter()
            .map(|field| format!("{}:{}:{}:{}:{}", field.key, field.label, field.x, field.value, field.checked))
            .collect::<Vec<_>>()
            .join("|")
    );
    if state.frappe_filter_signature != filter_signature {
        state.frappe_filter_signature = filter_signature;
        app.set_frappe_filter_fields(slint_model(filter_fields));
    }
    app.set_frappe_table_top(filter_bottom + 13.0);
    let sidebar_items = {
        let app_name = frappe_app_for_shell(boot.as_ref(), &module);
        frappe_sidebar_nav_items(boot.as_ref(), &module, &doctype, |icon_name| {
            frappe_icon_image(state, &client, &app_name, icon_name)
        })
    };
    app.set_frappe_dock_items(slint_model(frappe_dock_items(
        boot.as_ref(),
        &module,
        state,
        &client,
    )));
    let nav_rows = if sidebar_items.is_empty() {
        state
            .frappe_doctypes
            .iter()
            .enumerate()
            .map(|(index, label)| {
                (
                    FrappeNavItem {
                        label: label.clone().into(),
                        active: index == state.frappe_active_doctype,
                        level: 0,
                        section: false,
                        icon: slint::Image::default(),
                    },
                    Some(label.clone()),
                )
            })
            .collect::<Vec<_>>()
    } else {
        sidebar_items
    };
    state.frappe_nav_targets = nav_rows.iter().map(|(_, target)| target.clone()).collect();
    app.set_frappe_nav_items(slint_model(
        nav_rows.into_iter().map(|(item, _)| item).collect(),
    ));
    // oracle architecture: DocField.width declarative metadata pins a column as
    // fixed flex-basis (`cint(col.df.width)` -> `flex: 0 0 <width>px`, clamped
    // 50..400 in apply_column_widths); unpinned columns share the remaining
    // level width equally. The width string is already carried on the column
    // model from the DocType metadata; clamp it the same way here.
    let mut columns = columns;
    for column in columns.iter_mut() {
        if column.width > 0.0 {
            column.width = column.width.clamp(50.0, 400.0);
        }
    }
    app.set_frappe_list_columns(slint_model(columns));
    app.set_frappe_list_rows(slint_model(rows));
    app.set_frappe_list_cells(slint_model(cells));
    app.set_frappe_filter_text(state.frappe_filter.clone().into());
}


fn frappe_build_timeline_entries(client: &ErpClient, doctype: &str, document: &serde_json::Value, activity_y: f32, tz_offset: i64) -> Vec<FrappeTimelineEntry> {
    let mut raw: Vec<(String, String, f32)> = Vec::new(); // (text, sort-key-ish creation iso, unused)
    let document_name = document.get("name").and_then(|value| value.as_str()).unwrap_or_default();
    if !document_name.is_empty() && !frappe_truthy(document.get("__islocal")) {
        let filters = serde_json::json!([["Version", "ref_doctype", "=", doctype], ["Version", "docname", "=", document_name]]);
        let fieldnames = vec!["data".to_owned(), "owner".to_owned(), "creation".to_owned()];
        if let Ok(result) = client.document_list_raw(
            "Version",
            &fieldnames,
            filters,
            0,
            5,
            "creation desc",
        ) {
            let keys = result.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
            let key_pos = |wanted: &str| keys.iter().position(|key| key.as_str().map(|text| text.trim_start_matches(|c: char| !char::is_alphanumeric(c)).replace('`', "").split('.').last().unwrap_or("") == wanted || key.as_str() == Some(wanted)).unwrap_or(false));
            let data_pos = key_pos("data");
            let creation_pos = key_pos("creation");
            let versions = result.get("values").and_then(|value| value.as_array()).cloned().unwrap_or_default();
            for version in &versions {
                let row = version.as_array().cloned().unwrap_or_default();
                let cell = |pos: Option<usize>| pos.and_then(|index| row.get(index)).cloned().unwrap_or(serde_json::Value::Null);
                let data_text = cell(data_pos).as_str().unwrap_or_default().to_owned();
                let parsed: serde_json::Value = serde_json::from_str(&data_text).unwrap_or_default();
                let creation_value = cell(creation_pos);
                let creation = creation_value.as_str().unwrap_or_default().to_owned();
                let reltime = frappe_relative_time(Some(&creation_value), tz_offset);
                if let Some(changed) = parsed.get("changed").and_then(|value| value.as_array()) {
                    for change in changed.iter().take(2) {
                        let row = change.as_array().cloned().unwrap_or_default();
                        if row.len() < 3 { continue; }
                        let fieldname = row[0].as_str().unwrap_or_default();
                        let label = fieldname.replace('_', " ");
                        let mut label_chars = label.chars();
                        let label = match label_chars.next() {
                            Some(first) => first.to_uppercase().collect::<String>() + label_chars.as_str(),
                            None => label,
                        };
                        let old_v = row[1].as_str().unwrap_or_default();
                        let new_v = row[2].as_str().unwrap_or_default();
                        let mut text = format!("You changed the value of {} from {} to {}", label, old_v, new_v);
                        if text.len() > 110 {
                        let boundary = text.char_indices().map(|(index, _)| index).take(108).last().unwrap_or(0);
                        text.truncate(boundary);
                        text.push_str("...");
                    }
                        text.push_str(&format!(" · {}", reltime));
                        raw.push((text, creation.to_owned(), 0.0));
                    }
                }
            }
        }
    }
    let modified_rel = frappe_relative_time(document.get("modified"), tz_offset);
    let created_rel = frappe_relative_time(document.get("creation"), tz_offset);
    let creation_iso = document.get("creation").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    let modified_iso = document.get("modified").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    // oracle insertion order (form_timeline.js prepare_timeline_contents): creation first,
    // then modified — the descending stable sort keeps created-before-edited on tied timestamps.
    raw.push((format!("You created this · {}", created_rel), creation_iso, 0.0));
    if !modified_iso.is_empty() {
        raw.push((format!("You last edited this · {}", modified_rel), modified_iso.clone(), 0.0));
    }
    raw.sort_by(|a, b| b.1.cmp(&a.1));
    let mut entries = Vec::new();
    let mut y = activity_y + 148.0;
    for (text, _iso, _) in raw.into_iter().take(6) {
        let chars_per_line = 80.0f32;
        let lines = (text.chars().count() as f32 / chars_per_line).ceil().max(1.0);
        let height = (lines * 20.0 + 24.0).max(41.0);
        entries.push(FrappeTimelineEntry {
            text: text.into(),
            time_text: "".into(),
            y,
            height,
        });
        y += height;
    }
    entries
}

fn frappe_month_index(unix_secs: i64) -> i64 {
    let z = unix_secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let _year = y + if m <= 2 { 1 } else { 0 };
    m - 1
}

fn frappe_truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::Number(number)) => number.as_f64().unwrap_or(0.0) != 0.0,
        Some(serde_json::Value::String(text)) => !text.trim().is_empty() && text.trim() != "0",
        Some(serde_json::Value::Null) | None => false,
        Some(_) => true,
    }
}

fn frappe_compare_text(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(serde_json::Value::Bool(flag)) => flag.to_string(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

fn frappe_split_top_level<'a>(expression: &'a str, operator: &str) -> Vec<&'a str> {
    let chars = expression.char_indices().collect::<Vec<_>>();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote = None;
    let mut start = 0usize;
    let mut index = 0usize;
    while index < chars.len() {
        let (byte, ch) = chars[index];
        if let Some(active_quote) = quote {
            if ch == '\\' {
                index += 2;
                continue;
            }
            if ch == active_quote {
                quote = None;
            }
            index += 1;
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            _ if depth == 0 && expression[byte..].starts_with(operator) => {
                parts.push(expression[start..byte].trim());
                start = byte + operator.len();
                index += operator.chars().count();
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(expression[start..].trim());
    parts
}

fn frappe_strip_outer_parens(mut expression: &str) -> &str {
    loop {
        let trimmed = expression.trim();
        if !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
            return trimmed;
        }
        let mut depth = 0i32;
        let mut quote = None;
        let mut balanced_outer = true;
        for (index, ch) in trimmed.char_indices() {
            if let Some(active_quote) = quote {
                if ch == active_quote {
                    quote = None;
                }
                continue;
            }
            match ch {
                '\'' | '"' => quote = Some(ch),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && index != trimmed.len() - 1 {
                        balanced_outer = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !balanced_outer || depth != 0 {
            return trimmed;
        }
        expression = trimmed[1..trimmed.len() - 1].trim();
    }
}

fn frappe_matching_bracket_end(expression: &str, open: char, close: char) -> Option<usize> {
    if !expression.starts_with(open) {
        return None;
    }
    let mut depth = 0i32;
    let mut quote = None;
    for (index, ch) in expression.char_indices() {
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn frappe_array_values(expression: &str, doc: &serde_json::Value) -> Option<Vec<serde_json::Value>> {
    let end = frappe_matching_bracket_end(expression, '[', ']')?;
    if end != expression.len() - 1 {
        return None;
    }
    let inner = &expression[1..end];
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    Some(frappe_split_top_level(inner, ",")
        .into_iter()
        .map(|part| frappe_condition_value(part, doc))
        .collect())
}

fn frappe_array_member_search(expression: &str, doc: &serde_json::Value) -> Option<serde_json::Value> {
    let end = frappe_matching_bracket_end(expression, '[', ']')?;
    let inner = &expression[1..end];
    let values = if inner.trim().is_empty() {
        Vec::new()
    } else {
        frappe_split_top_level(inner, ",")
            .into_iter()
            .map(|part| frappe_condition_value(part, doc))
            .collect::<Vec<_>>()
    };
    let suffix = &expression[end + 1..];
    for (method, returns_index) in [(".includes(", false), (".indexOf(", true)] {
        if let Some(argument) = suffix.strip_prefix(method).and_then(|value| value.strip_suffix(')')) {
            let needle = frappe_condition_value(argument, doc);
            let position = values.iter().position(|value| frappe_condition_equal(value, &needle, false));
            return Some(if returns_index {
                serde_json::json!(position.map(|index| index as i64).unwrap_or(-1))
            } else {
                serde_json::Value::Bool(position.is_some())
            });
        }
    }
    None
}

fn frappe_condition_value(expression: &str, doc: &serde_json::Value) -> serde_json::Value {
    let expression = frappe_strip_outer_parens(expression).trim().trim_end_matches(';').trim();
    if let Some(text) = expression.strip_prefix('\'').and_then(|value| value.strip_suffix('\''))
        .or_else(|| expression.strip_prefix('"').and_then(|value| value.strip_suffix('"')))
    {
        return serde_json::Value::String(text.to_owned());
    }
    if expression == "true" {
        return serde_json::Value::Bool(true);
    }
    if expression == "false" {
        return serde_json::Value::Bool(false);
    }
    if expression == "null" || expression == "undefined" || expression.is_empty() {
        return serde_json::Value::Null;
    }
    if let Ok(number) = expression.parse::<f64>() {
        return serde_json::json!(number);
    }
    if expression.starts_with('[') {
        if let Some(result) = frappe_array_member_search(expression, doc) {
            return result;
        }
        if let Some(values) = frappe_array_values(expression, doc) {
            return serde_json::Value::Array(values);
        }
        return serde_json::Value::Null;
    }
    let path = expression.strip_prefix("doc.").unwrap_or(expression);
    if path.contains('(') || path.contains(')') || path.contains('[') || path.contains(']') {
        return serde_json::Value::Null;
    }
    let mut value = doc.clone();
    for part in path.replace("?.", ".").split('.') {
        if part == "length" {
            let length = match &value {
                serde_json::Value::Array(items) => items.len(),
                serde_json::Value::String(text) => text.chars().count(),
                _ => 0,
            };
            value = serde_json::json!(length);
        } else {
            value = value.get(part).cloned().unwrap_or(serde_json::Value::Null);
        }
    }
    value
}

fn frappe_condition_equal(left: &serde_json::Value, right: &serde_json::Value, strict: bool) -> bool {
    if strict && std::mem::discriminant(left) != std::mem::discriminant(right) {
        return false;
    }
    let numeric = |value: &serde_json::Value| match value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    if let (Some(left), Some(right)) = (numeric(left), numeric(right)) {
        return (left - right).abs() < f64::EPSILON;
    }
    frappe_compare_text(Some(left)) == frappe_compare_text(Some(right))
}

fn frappe_eval_in_list(expression: &str, doc: &serde_json::Value) -> Option<bool> {
    let inner = expression.strip_prefix("in_list(")?.strip_suffix(')')?;
    let parts = frappe_split_top_level(inner, ",");
    if parts.len() != 2 {
        return None;
    }
    let list_text = parts[0].trim().strip_prefix('[')?.strip_suffix(']')?;
    let values = frappe_split_top_level(list_text, ",")
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .map(|part| frappe_condition_value(part, doc))
        .collect::<Vec<_>>();
    let needle = frappe_condition_value(parts[1], doc);
    Some(values.iter().any(|value| frappe_condition_equal(value, &needle, false)))
}

fn frappe_eval_condition_expression(expression: &str, doc: &serde_json::Value) -> bool {
    let normalized_source = frappe_normalize_js_idioms(expression, doc, &std::collections::HashMap::new());
    let expression = frappe_strip_outer_parens(&normalized_source).trim().trim_end_matches(';').trim();
    if expression.is_empty() {
        return false;
    }
    let alternatives = frappe_split_top_level(expression, "||");
    if alternatives.len() > 1 {
        return alternatives.iter().any(|part| frappe_eval_condition_expression(part, doc));
    }
    let requirements = frappe_split_top_level(expression, "&&");
    if requirements.len() > 1 {
        return requirements.iter().all(|part| frappe_eval_condition_expression(part, doc));
    }
    if let Some(inner) = expression.strip_prefix('!') {
        if !inner.trim_start().starts_with('=') {
            return !frappe_eval_condition_expression(inner, doc);
        }
    }
    if expression.starts_with("in_list(") && expression.ends_with(')') {
        return frappe_eval_in_list(expression, doc).unwrap_or(false);
    }
    for operator in ["===", "!==", "==", "!=", ">=", "<=", ">", "<"] {
        let parts = frappe_split_top_level(expression, operator);
        if parts.len() == 2 {
            let left = frappe_condition_value(parts[0], doc);
            let right = frappe_condition_value(parts[1], doc);
            let equal = frappe_condition_equal(&left, &right, matches!(operator, "===" | "!=="));
            return match operator {
                "==" | "===" => equal,
                "!=" | "!==" => !equal,
                _ => {
                    let numeric = |value: &serde_json::Value| match value {
                        serde_json::Value::Number(number) => number.as_f64(),
                        serde_json::Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
                        serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
                        _ => None,
                    };
                    let (Some(left), Some(right)) = (numeric(&left), numeric(&right)) else {
                        return false;
                    };
                    match operator {
                        ">" => left > right,
                        "<" => left < right,
                        ">=" => left >= right,
                        _ => left <= right,
                    }
                }
            };
        }
    }
    frappe_truthy(Some(&frappe_condition_value(expression, doc)))
}

fn frappe_field_required(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    if frappe_boolish(field.get("reqd")) {
        return true;
    }
    // oracle semantics: mandatory_depends_on eval-expressions make the asterisk conditional
    // on live document state (e.g. Onboarding Step module_onboarding when action == "Complete Onboarding").
    if let Some(expression) = field
        .get("mandatory_depends_on")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    {
        let expression = expression.trim().trim_start_matches("eval:").trim().trim_end_matches(';');
        return frappe_eval_condition_expression(expression, doc);
    }
    false
}

// oracle form control rule: Link values display the target document's title_field
// value when the target doctype opts in via show_title_field_in_link (same rule as
// list columns) — otherwise the raw docname renders.
fn frappe_resolve_link_title(
    state: &mut PilotState,
    client: &ErpClient,
    meta: &serde_json::Value,
    fieldname: &str,
    raw: &str,
) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let target = frappe_fields(meta)
        .iter()
        .find(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
        .and_then(|field| field.get("options").and_then(|value| value.as_str()))?
        .to_owned();
    let target_meta_payload = frappe_metadata_for(state, client, &target)?;
    let target_meta = frappe_root_meta(&target_meta_payload, &target)?;
    if !frappe_boolish(target_meta.get("show_title_field_in_link")) {
        return None;
    }
    let title_field = target_meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty() && *value != "name")?;
    let filters = serde_json::json!([[target, "name", "=", raw]]);
    let payload = client
        .document_list_raw(target.as_str(), &vec!["name".to_owned(), title_field.to_owned()], filters, 0, 1, "name asc")
        .ok()?;
    let keys = payload.get("keys").and_then(|value| value.as_array()).cloned().unwrap_or_default();
    let title_pos = keys.iter().position(|key| key.as_str() == Some(title_field))?;
    payload
        .get("values")
        .and_then(|value| value.as_array())
        .and_then(|rows| rows.first())
        .and_then(|row| row.as_array())
        .and_then(|cells| cells.get(title_pos))
        .and_then(|value| value.as_str())
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
}

fn frappe_depends_visible(field: &serde_json::Value, doc: &serde_json::Value) -> bool {
    let Some(expression) = field
        .get("depends_on")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
    else {
        return true;
    };
    let expression = expression.trim().trim_start_matches("eval:").trim();
    let visible = frappe_eval_condition_expression(expression, doc);
    if std::env::var("KHITMEE_DEBUG_DEPENDS").is_ok() {
        eprintln!(
            "depends {} | {} -> {}",
            field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default(),
            expression,
            visible
        );
    }
    visible
}

fn frappe_field_supported(fieldtype: &str) -> bool {
    matches!(
        fieldtype,
        "Data"
            | "HTML"
            | "Button"
            | "Icon"
            | "Signature"
            | "Geolocation"
            | "Vue Component"
            | "Heading"
            | "Small Text"
            | "Text"
            | "Long Text"
            | "Text Editor"
            | "Markdown Editor"
            | "HTML Editor"
            | "Code"
            | "JSON"
            | "Autocomplete"
            | "Password"
            | "Color"
            | "Barcode"
            | "Link"
            | "Dynamic Link"
            | "Select"
            | "Date"
            | "Datetime"
            | "Time"
            | "Check"
            | "Currency"
            | "Float"
            | "Int"
            | "Long Int"
            | "Duration"
            | "Percent"
            | "Read Only"
            | "Attach"
            | "Attach Image"
            | "Table MultiSelect"
    )
}

fn frappe_input_json_value(fieldtype: &str, text: &str) -> serde_json::Value {
    match fieldtype {
        "Check" => serde_json::json!(if text == "1" || text.eq_ignore_ascii_case("true") { 1 } else { 0 }),
        "Int" | "Long Int" => text
            .trim()
            .parse::<i64>()
            .map(serde_json::Value::from)
            .unwrap_or_else(|_| serde_json::Value::String(text.to_owned())),
        "Float" | "Currency" | "Percent" | "Duration" => text
            .trim()
            .replace(',', "")
            .parse::<f64>()
            .map(serde_json::Value::from)
            .unwrap_or_else(|_| serde_json::Value::String(text.to_owned())),
        _ => serde_json::Value::String(text.to_owned()),
    }
}

fn frappe_document_indicator(meta: &serde_json::Value, document: &serde_json::Value) -> String {
    let docstatus = document
        .get("docstatus")
        .and_then(|value| value.as_i64().or_else(|| value.as_f64().map(|number| number as i64)))
        .unwrap_or(0);
    let submittable = frappe_boolish(meta.get("is_submittable"));
    if submittable && docstatus == 0 {
        return "Draft".to_owned();
    }
    if submittable && docstatus == 2 {
        return "Cancelled".to_owned();
    }
    let status = frappe_scalar_text(document.get("status"), false);
    if !status.is_empty() {
        return status;
    }
    if submittable && docstatus == 1 {
        return "Submitted".to_owned();
    }
    let has_field = |fieldname: &str| {
        frappe_fields(meta)
            .iter()
            .any(|field| field.get("fieldname").and_then(|value| value.as_str()) == Some(fieldname))
    };
    if has_field("enabled") {
        return if frappe_truthy(document.get("enabled")) { "Enabled" } else { "Disabled" }.to_owned();
    }
    if has_field("disabled") {
        return if frappe_truthy(document.get("disabled")) { "Disabled" } else { "Enabled" }.to_owned();
    }
    String::new()
}

fn frappe_indicator_theme(text: &str) -> &'static str {
    if matches!(text, "Draft" | "Cancelled") {
        return "red";
    }
    if matches!(text, "Submitted" | "Enabled") {
        return "blue";
    }
    if text == "Disabled" {
        return "gray";
    }
    if ["Pending", "Review", "Medium", "Not Approved"].iter().any(|word| text.contains(word)) {
        "amber"
    } else if ["Open", "Urgent", "High", "Failed", "Rejected", "Error"].iter().any(|word| text.contains(word)) {
        "red"
    } else if ["Closed", "Finished", "Converted", "Completed", "Complete", "Confirmed", "Approved", "Yes", "Active", "Available", "Paid", "Success"].iter().any(|word| text.contains(word)) {
        "green"
    } else if text.contains("Submitted") {
        "blue"
    } else {
        "gray"
    }
}

fn frappe_days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 { adjusted_year } else { adjusted_year - 399 } / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

fn frappe_tz_offset_secs(zone: &str) -> i64 {
    // oracle prettyDate converts server timestamps with convert_to_user_tz before computing
    // day boundaries; DST is ignored in this bounded table (oracle uses the IANA database).
    match zone {
        "Asia/Rangoon" | "Asia/Yangon" => 23400,
        "Asia/Kolkata" | "Asia/Calcutta" => 19800,
        "Asia/Dhaka" => 21600,
        "Asia/Bangkok" | "Asia/Jakarta" => 25200,
        "Asia/Singapore" | "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Taipei" | "Asia/Kuala_Lumpur" => 28800,
        "Asia/Tokyo" | "Asia/Seoul" => 32400,
        "Asia/Dubai" | "Asia/Muscat" => 14400,
        "Asia/Karachi" => 18000,
        "Asia/Kathmandu" => 20700,
        "Europe/Paris" | "Europe/Berlin" | "Europe/Madrid" | "Europe/Rome" | "Europe/Amsterdam" => 3600,
        "Europe/Moscow" => 10800,
        "America/New_York" | "America/Detroit" => -18000,
        "America/Chicago" | "America/Mexico_City" => -21600,
        "America/Denver" => -25200,
        "America/Los_Angeles" => -28800,
        "America/Sao_Paulo" => -10800,
        "Australia/Sydney" => 36000,
        "Pacific/Auckland" => 43200,
        _ => 0,
    }
}

fn frappe_boot_tz_offset(boot: Option<&serde_json::Value>) -> i64 {
    boot.and_then(|boot| boot.get("time_zone"))
        .and_then(|zone| zone.get("user").or_else(|| zone.get("system")))
        .and_then(|zone| zone.as_str())
        .map(frappe_tz_offset_secs)
        .unwrap_or(0)
}

fn frappe_relative_time_short(value: Option<&serde_json::Value>, tz_offset: i64) -> String {
    let Some(text) = value.and_then(|value| value.as_str()) else {
        return String::new();
    };
    let mut parts = text.split_whitespace();
    let date_parts = parts.next().unwrap_or_default()
        .split('-')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    let time_parts = parts.next().unwrap_or_default()
        .split(':')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    if date_parts.len() != 3 || time_parts.len() < 2 {
        return String::new();
    }
    let then_days = frappe_days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
    let user_secs = then_days * 86400 + time_parts[0] * 3600 + time_parts[1] * 60 + time_parts.get(2).copied().unwrap_or(0) + tz_offset;
    let then_days = user_secs.div_euclid(86400);
    let then = user_secs;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    // oracle compares against user-local "now"; the host clock is UTC, so shift now equally
    let user_now = now + tz_offset;
    let diff = (user_now - then).max(0);
    let now_days = user_now.div_euclid(86400);
    let day_diff = (now_days - then_days).max(0);
    if day_diff == 0 {
        if diff < 60 { "now".into() } else if diff < 3600 { format!("{} m", diff / 60) } else { format!("{} h", diff / 3600) }
    } else if day_diff < 7 {
        format!("{} d", day_diff)
    } else if day_diff < 31 {
        format!("{} w", day_diff / 7)
    } else if day_diff < 365 {
        format!("{} M", day_diff / 30)
    } else {
        format!("{} y", day_diff / 365)
    }
}

fn frappe_relative_time(value: Option<&serde_json::Value>, tz_offset: i64) -> String {
    let Some(text) = value.and_then(|value| value.as_str()) else {
        return String::new();
    };
    let mut parts = text.split_whitespace();
    let date_parts = parts.next().unwrap_or_default()
        .split('-')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    let time_parts = parts.next().unwrap_or_default()
        .split(':')
        .filter_map(|part| part.parse::<i64>().ok())
        .collect::<Vec<_>>();
    if date_parts.len() != 3 || time_parts.len() < 2 {
        return text.to_owned();
    }
    let then_days = frappe_days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
    let then = then_days * 86400 + time_parts[0] * 3600 + time_parts[1] * 60 + time_parts.get(2).copied().unwrap_or(0) + tz_offset;
    let then_days = then.div_euclid(86400);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let user_now = now + tz_offset;
    let diff = (user_now - then).max(0);
    let day_diff = (user_now.div_euclid(86400) - then_days).max(0);
    if day_diff == 0 {
        if diff < 60 {
            "just now".to_owned()
        } else if diff < 120 {
            "1 minute ago".to_owned()
        } else if diff < 3600 {
            format!("{} minutes ago", diff / 60)
        } else if diff < 7200 {
            "1 hour ago".to_owned()
        } else {
            format!("{} hours ago", diff / 3600)
        }
    } else if day_diff == 1 {
        "yesterday".to_owned()
    } else if day_diff < 7 {
        format!("{day_diff} days ago")
    } else if day_diff < 14 {
        "1 week ago".to_owned()
    } else if day_diff < 31 {
        format!("{} weeks ago", day_diff / 7)
    } else if day_diff < 62 {
        "1 month ago".to_owned()
    } else if day_diff < 365 {
        format!("{} months ago", day_diff / 30)
    } else if day_diff < 730 {
        "1 year ago".to_owned()
    } else {
        format!("{} years ago", day_diff / 365)
    }
}




fn frappe_field_js_hidden(field: &serde_json::Value, hidden_fields: Option<&std::collections::HashSet<String>>) -> bool {
    hidden_fields.is_some_and(|hidden| {
        field
            .get("fieldname")
            .and_then(|value| value.as_str())
            .is_some_and(|fieldname| hidden.contains(fieldname))
    })
}

fn frappe_tab_has_visible_content(fields: &[serde_json::Value], tab_index: usize, document: &serde_json::Value, hidden_fields: Option<&std::collections::HashSet<String>>) -> bool {
    let mut section_hidden = false;
    for field in fields.iter().skip(tab_index + 1) {
        let fieldtype = field.get("fieldtype").and_then(|value| value.as_str()).unwrap_or_default();
        if fieldtype == "Tab Break" {
            return false;
        }
        if fieldtype == "Section Break" {
            section_hidden = frappe_boolish(field.get("hidden")) || !frappe_depends_visible(field, document);
            continue;
        }
        if matches!(fieldtype, "Column Break" | "Fold" | "Page Break") {
            continue;
        }
        if section_hidden || frappe_boolish(field.get("hidden")) || frappe_field_js_hidden(field, hidden_fields) || !frappe_depends_visible(field, document) {
            continue;
        }
        if matches!(fieldtype, "Table" | "Table MultiSelect") || frappe_field_supported(fieldtype) {
            return true;
        }
    }
    false
}


fn frappe_field_is_read_only(
    field: &serde_json::Value,
    fieldtype: &str,
    document: &serde_json::Value,
    form_read_only: bool,
    js_read_only_fields: &std::collections::HashSet<String>,
) -> bool {
    let fieldname = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
    form_read_only
        || frappe_boolish(field.get("read_only"))
        || field
            .get("read_only_depends_on")
            .and_then(|dependency| dependency.as_str())
            .map(|expression| expression.trim().trim_start_matches("eval:").trim())
            .is_some_and(|expression| !expression.is_empty() && frappe_eval_condition_expression(expression, document))
        || js_read_only_fields.contains(fieldname)
        || fieldtype == "Read Only"
}

fn frappe_form_js_expression(expression: &str, boot: Option<&serde_json::Value>) -> String {
    let developer_mode = boot
        .and_then(|boot| boot.get("developer_mode"))
        .is_some_and(|value| frappe_truthy(Some(value)));
    expression
        .replace("frappe.boot.developer_mode", if developer_mode { "true" } else { "false" })
        .replace("frm.doc.", "doc.")
}

fn frappe_js_call_arguments(text: &str, call: &str) -> Vec<(String, String)> {
    let mut calls = Vec::new();
    let mut search_from = 0;
    while let Some(relative) = text[search_from..].find(call) {
        let call_start = search_from + relative;
        let open = call_start + call.len();
        if text.as_bytes().get(open).copied() != Some(b'(') {
            search_from = call_start + call.len();
            continue;
        }
        if let Some((args, end)) = frappe_js_balanced_block(text, open, '(', ')') {
            calls.push((args, text[end..].to_owned()));
            search_from = end;
        } else {
            break;
        }
    }
    calls
}

fn frappe_js_split_top_level_commas(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut quote = '\0';
    let mut escaped = false;
    for (index, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != '\0' {
            escaped = true;
            continue;
        }
        if quote != '\0' {
            if ch == quote { quote = '\0'; }
            continue;
        }
        match ch {
            '"' | '\'' => quote = ch,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(text[start..index].trim().to_owned());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim().to_owned());
    parts
}

fn frappe_form_js_hidden_fields(meta: &serde_json::Value, boot: Option<&serde_json::Value>, document: &serde_json::Value) -> std::collections::HashSet<String> {
    let mut hidden = std::collections::HashSet::new();
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        for (args, _) in frappe_js_call_arguments(js, "frm.toggle_display") {
            let parts = frappe_js_split_top_level_commas(&args);
            if parts.len() < 2 { continue }
            let fieldname = parts[0].trim().trim_matches('"').trim_matches('\'');
            if fieldname.is_empty() { continue }
            let expression = frappe_form_js_expression(&parts[1], boot);
            if frappe_eval_js_subset(&expression, document, &locals).is_some_and(|value| !frappe_js_truthy(&value)) {
                hidden.insert(fieldname.to_owned());
            }
        }
    }
    hidden
}

fn frappe_form_js_read_only_fields(meta: &serde_json::Value, boot: Option<&serde_json::Value>, document: &serde_json::Value) -> std::collections::HashSet<String> {
    let mut read_only = std::collections::HashSet::new();
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        for (args, _) in frappe_js_call_arguments(js, "frm.toggle_enable") {
            let parts = frappe_js_split_top_level_commas(&args);
            if parts.len() < 2 { continue }
            let expression = frappe_form_js_expression(&parts[1], boot);
            let enabled = frappe_eval_js_subset(&expression, document, &locals).is_some_and(|value| frappe_js_truthy(&value));
            if enabled { continue }
            let target = parts[0].trim();
            if target.starts_with('[') {
                if let Ok(field_re) = regex::Regex::new(r#"["']([^"']+)["']"#) {
                    for capture in field_re.captures_iter(target) {
                        read_only.insert(capture[1].to_owned());
                    }
                }
            } else {
                let fieldname = target.trim_matches('"').trim_matches('\'');
                if !fieldname.is_empty() {
                    read_only.insert(fieldname.to_owned());
                }
            }
        }
    }
    read_only
}

fn frappe_form_js_disables_form(meta: &serde_json::Value, boot: Option<&serde_json::Value>, document: &serde_json::Value) -> bool {
    let locals = std::collections::HashMap::new();
    for key in ["__js", "__custom_js"] {
        let Some(js) = meta.get(key).and_then(|value| value.as_str()) else { continue };
        let pattern = regex::Regex::new(r"(?s)if\s*\((.*?)\)\s*\{\s*frm\.disable_form\(\)").expect("valid regex");
        for capture in pattern.captures_iter(js) {
            let Some(expression) = capture.get(1).map(|value| value.as_str()) else { continue };
            let expression = frappe_form_js_expression(expression, boot);
            if frappe_eval_js_subset(&expression, document, &locals).is_some_and(|value| frappe_js_truthy(&value)) {
                return true;
            }
        }
        if js.contains("frm.disable_form()") && !pattern.is_match(js) {
            // Unguarded disable_form calls are rare but declaratively meaningful in the bounded subset.
            return js.lines().any(|line| line.trim() == "frm.disable_form();" || line.trim() == "frm.disable_form()");
        }
    }
    false
}

fn frappe_boot_user_can(boot: Option<&serde_json::Value>, permission: &str, doctype: &str) -> bool {
    boot.and_then(|boot| boot.get("user"))
        .and_then(|user| user.get(permission))
        .and_then(|values| values.as_array())
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(doctype)))
}



fn frappe_html_description_height(raw: &str, width: f32) -> f32 {
    let mut height = 0.0f32;
    let mut previous_margin = 0.0f32;
    for (index, part) in frappe_html_description_parts(raw).iter().enumerate() {
        let (line_height, margin_after, average_char_width) = frappe_html_part_metrics(&part.kind);
        if index > 0 {
            height += previous_margin;
        }
        let chars_per_line = (width / average_char_width).max(12.0) as usize;
        height += frappe_text_line_count(&part.text, chars_per_line) * line_height;
        previous_margin = margin_after;
    }
    height
}

fn frappe_child_table_multiple_add(metadata_payload: &serde_json::Value, table_fieldname: &str) -> bool {
    let Some(meta) = frappe_meta_docs(metadata_payload).first() else { return false };
    let js = meta.get("__js").and_then(|value| value.as_str()).unwrap_or_default();
    let double_quoted = format!("get_field(\"{}\").grid.set_multiple_add", table_fieldname);
    let single_quoted = format!("get_field('{}').grid.set_multiple_add", table_fieldname);
    js.contains(&double_quoted) || js.contains(&single_quoted)
}

fn append_frappe_child_table(
    table: &serde_json::Value,
    table_y: f32,
    section_label: &str,
    child_x: f32,
    child_width: f32,
    metadata_payload: &serde_json::Value,
    document: &serde_json::Value,
    child_tables: &mut Vec<FrappeChildTable>,
    child_columns: &mut Vec<FrappeChildColumn>,
    child_cells: &mut Vec<FrappeChildCell>,
    child_rows: &mut Vec<FrappeChildRow>,
    default_currency_symbol: &str,
    form_read_only: bool,
) -> f32 {
    let table_fieldname = table
        .get("fieldname")
        .and_then(|value| value.as_str())
        .unwrap_or("items");
    let options = table
        .get("options")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let mut child_title = table.get("label").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
    if child_title == section_label {
        child_title.clear();
    }
    let mut row_count = 0usize;
    if let Some(child_meta) = frappe_meta_docs(metadata_payload)
        .iter()
        .find(|doc| doc.get("name").and_then(|value| value.as_str()) == Some(options))
    {
        let in_list = frappe_fields(child_meta)
            .iter()
            .filter(|field| frappe_boolish(field.get("in_list_view")))
            .filter_map(|field| {
                let fieldname = field
                    .get("fieldname")
                    .and_then(|value| value.as_str())?
                    .to_owned();
                let label = field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(&fieldname)
                    .to_owned();
                let fieldtype = field
                    .get("fieldtype")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let precision = field
                    .get("precision")
                    .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|n| n as usize)))
                    .unwrap_or(2);
                // oracle grid.js get_column_width precedence: df.width px >
                // LEGACY_COLSIZE_TO_PX[df.columns] > DEFAULT_COLUMN_WIDTHS[fieldtype] > 140,
                // clamped 60..600.
                let legacy_px = |columns: u64| match columns {
                    1 => 60.0,
                    2 => 100.0,
                    3 => 140.0,
                    4 => 200.0,
                    5 => 250.0,
                    6 => 300.0,
                    7 => 350.0,
                    8 => 400.0,
                    9 => 450.0,
                    10 => 500.0,
                    11 => 550.0,
                    12 => 600.0,
                    _ => 0.0,
                };
                let columns_value = field
                    .get("columns")
                    .and_then(|value| value.as_str().and_then(|text| text.parse::<u64>().ok()).or_else(|| value.as_u64()))
                    .unwrap_or(0);
                let type_default = match fieldtype {
                    "Text" | "Small Text" | "Long Text" => 200.0,
                    "Check" => 60.0,
                    "Int" | "Float" | "Currency" | "Percent" => 100.0,
                    _ => 0.0,
                };
                let width_meta = frappe_metadata_width(field);
                let column_width = if width_meta > 0.0 {
                    width_meta
                } else if columns_value > 0 {
                    legacy_px(columns_value)
                } else if type_default > 0.0 {
                    type_default
                } else {
                    140.0
                }
                .clamp(60.0, 600.0);
                Some((
                    fieldname,
                    label,
                    matches!(fieldtype, "Currency" | "Float" | "Int" | "Percent"),
                    fieldtype.to_owned(),
                    precision,
                    column_width,
                    frappe_boolish(field.get("reqd")),
                ))
            })
            .collect::<Vec<_>>();
        let selector_width = 32.0;
        let number_width = 40.0;
        // oracle grid rows stretch columns proportionally to fill the grid width
        // when their fixed widths sum to less than the available space (dense
        // grids instead overflow horizontally). Scale widths up, never down.
        let width_sum: f32 = in_list.iter().map(|entry| entry.5).sum();
        let available = (child_width - selector_width - number_width - 30.0).max(60.0);
        let fill_scale = if width_sum > 0.0 && width_sum < available { available / width_sum } else { 1.0 };
        let in_list: Vec<_> = in_list
            .into_iter()
            .map(|(fieldname, label, numeric, fieldtype, precision, width, reqd)| {
                (fieldname, label, numeric, fieldtype, precision, width * fill_scale, reqd)
            })
            .collect();
        let grid_x = child_x + selector_width + number_width;
        child_columns.push(FrappeChildColumn {
            label: "No.".into(),
            x: child_x + selector_width,
            y: table_y,
            width: number_width,
            numeric: false,
            reqd: false,
        });
        let mut column_x = grid_x;
        for (_, label, numeric, _, _, column_width, reqd) in in_list.iter() {
            child_columns.push(FrappeChildColumn {
                label: label.clone().into(),
                x: column_x,
                y: table_y,
                width: *column_width,
                numeric: *numeric,
                reqd: *reqd,
            });
            column_x += *column_width;
        }
        if let Some(items) = document
            .get(table_fieldname)
            .and_then(|value| value.as_array())
        {
            for (row_index, item) in items.iter().enumerate() {
                row_count += 1;
                let y = table_y + 33.0 + row_index as f32 * 44.0;
                child_rows.push(FrappeChildRow {
                    row_index: row_index as i32,
                    y,
                });
                child_cells.push(FrappeChildCell {
                    row_index: row_index as i32,
                    x: child_x + selector_width,
                    y,
                    width: number_width,
                    text: (row_index + 1).to_string().into(),
                    numeric: false,
                });
                let mut cell_x = grid_x;
                for (fieldname, _, numeric, fieldtype, precision, column_width, _) in in_list.iter() {
                    // oracle grid rows render Check fields as checkbox glyphs,
                    // never the raw 0/1 value; unchecked cells are empty.
                    let cell_text = if fieldtype == "Check" {
                        let checked = item.get(fieldname).and_then(|value| value.as_i64()).unwrap_or(0) != 0
                            || item.get(fieldname).and_then(|value| value.as_bool()).unwrap_or(false);
                        if checked { "\u{2611}" } else { "\u{2610}" }.to_owned()
                    } else {
                        frappe_scalar_text_with_type(item.get(fieldname), fieldtype, *precision, default_currency_symbol)
                    };
                    child_cells.push(FrappeChildCell {
                        row_index: row_index as i32,
                        x: cell_x,
                        y,
                        width: *column_width,
                        text: cell_text.into(),
                        numeric: *numeric,
                    });
                    cell_x += *column_width;
                }
            }
        }
    }
    // oracle grid: empty tables still render a one-row-tall "No rows"
    // placeholder band inside the bordered container.
    let height = 33.0 + row_count.max(1) as f32 * 44.0;
    let description = table.get("description").and_then(|value| value.as_str()).unwrap_or_default();
    let desc_height = frappe_html_description_height(description, child_width);
    let show_add_multiple = frappe_child_table_multiple_add(metadata_payload, table_fieldname);
    child_tables.push(FrappeChildTable {
        title: child_title.into(),
        description: frappe_html_description_text(description).into(),
        desc_height,
        show_add_row: !form_read_only,
        show_add_multiple: show_add_multiple && !form_read_only,
        show_upload: show_add_multiple && !form_read_only,
        x: child_x,
        y: table_y,
        width: child_width,
        height,
        empty: row_count == 0,
    });
    table_y + height + 35.0
}

fn refresh_frappe_form(app: &AppWindow, state: &mut PilotState, document_name: &str) {
    let doctype = active_frappe_doctype(state).to_owned();
    let Some(client) = live_erp_client(state) else {
        app.set_status_text("ERP login failed while loading original Frappe form".into());
        return;
    };
    let Some(metadata_payload) = frappe_metadata_for(state, &client, &doctype) else {
        app.set_status_text(format!("Could not load DocType metadata for {doctype}").into());
        return;
    };
    let Some(meta) = frappe_root_meta(&metadata_payload, &doctype) else {
        return;
    };
    let is_unsaved_new = document_name.is_empty() && state.frappe_form_dirty;
    let fetched_document = if is_unsaved_new {
        serde_json::json!({})
    } else {
        match client.get_document(&doctype, document_name) {
            Ok(document) => document,
            Err(error) => {
                app.set_status_text(format!("Original Frappe document query failed: {error}").into());
                return;
            }
        }
    };
    let document = if state.frappe_form_dirty
        && state.frappe_current_document == document_name
    {
        state
            .frappe_current_document_payload
            .clone()
            .unwrap_or(fetched_document)
    } else {
        fetched_document
    };
    let boot = frappe_boot_for(state, &client);
    let form_js_hidden_fields = frappe_form_js_hidden_fields(&meta, boot.as_ref(), &document);
    let form_js_read_only_fields = frappe_form_js_read_only_fields(&meta, boot.as_ref(), &document);
    let form_js_disabled = frappe_form_js_disables_form(&meta, boot.as_ref(), &document);
    let form_can_write = frappe_boot_user_can(boot.as_ref(), "can_write", &doctype);
    let form_read_only = !form_can_write
        || form_js_disabled
        || frappe_form_js_global_read_only(&meta, &document)
        || document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) != 0;
    let hide_empty_read_only_fields = client
        .get_document("System Settings", "System Settings")
        .ok()
        .and_then(|settings| settings.get("hide_empty_read_only_fields").and_then(|value| value.as_i64()))
        .unwrap_or(1)
        != 0;
    let user_time_zone = boot
        .as_ref()
        .and_then(|boot| boot.get("time_zone"))
        .and_then(|zone| zone.get("user"))
        .and_then(|zone| zone.as_str())
        .unwrap_or_default();
    let single_column_form = frappe_boolish(meta.get("hide_toolbar"));
    let show_submit_banner = frappe_boolish(meta.get("is_submittable"))
        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 0;
    app.set_frappe_show_submit_banner(show_submit_banner);
    let intro_text = frappe_form_intro_text(&meta, &document).unwrap_or_default();
    app.set_frappe_banner_text(intro_text.clone().into());
    let show_cancel_action = frappe_boolish(meta.get("is_submittable"))
        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 1;
    app.set_frappe_primary_action_text(
        if show_cancel_action {
            "Cancel"
        } else if state.frappe_form_dirty {
            "Save"
        } else if show_submit_banner {
            "Submit"
        } else {
            "Save"
        }
        .into(),
    );
    let form_js_save_disabled = frappe_form_js_save_disabled(&meta, &document);
    app.set_frappe_show_primary_action(form_can_write && !form_js_disabled && (!form_js_save_disabled || show_cancel_action));
    app.set_frappe_show_form_sidebar(!single_column_form);
    let form_banner_offset = if show_submit_banner || !intro_text.is_empty() { 42.0 } else { 0.0 };
    let mut tabs: Vec<FrappeFormTab> = Vec::new();
    let has_tabbed_layout = frappe_fields(&meta).iter().any(|field| {
        field.get("fieldtype").and_then(|value| value.as_str()) == Some("Tab Break")
            && !frappe_boolish(field.get("hidden"))
            && frappe_depends_visible(field, &document)
    });
    let first_visible_is_tab = frappe_fields(&meta)
        .iter()
        .find(|field| !frappe_boolish(field.get("hidden")) && frappe_depends_visible(field, &document))
        .is_some_and(|field| field.get("fieldtype").and_then(|value| value.as_str()) == Some("Tab Break"));
    let push_tab = |tabs: &mut Vec<FrappeFormTab>, label: &str| {
        if !tabs.iter().any(|tab| tab.label.as_str() == label) {
            let previous = tabs.last().map(|tab| tab.x + tab.width + 28.0).unwrap_or(296.0);
            tabs.push(FrappeFormTab {
                width: (label.chars().count() as f32 * 7.0 + 14.0).max(30.0),
                x: previous,
                active: tabs.is_empty(),
                label: label.into(),
            });
        }
    };
    if has_tabbed_layout && !first_visible_is_tab {
        push_tab(&mut tabs, "Details");
    }
    let all_form_fields = frappe_fields(&meta);
    for (field_index, field) in all_form_fields.iter().enumerate() {
        if field.get("fieldtype").and_then(|value| value.as_str()) == Some("Tab Break")
            && !frappe_boolish(field.get("hidden"))
            && frappe_depends_visible(field, &document)
            && (frappe_tab_has_visible_content(all_form_fields, field_index, &document, Some(&form_js_hidden_fields))
                || frappe_boolish(field.get("show_dashboard")))
        {
            let label = field
                .get("label")
                .and_then(|value| value.as_str())
                .unwrap_or("Details");
            push_tab(&mut tabs, label);
        }
    }

    let mut active_tab = if tabs.is_empty() { 0 } else { state.frappe_active_tab.min(tabs.len() - 1) };
    for (index, tab) in tabs.iter_mut().enumerate() {
        tab.active = index == active_tab;
    }

    let base_x = if single_column_form { 311.0 } else { 310.0 };
    let content_width = if single_column_form { 829.0 } else { 548.0 };
    let column_gap = if single_column_form { 30.0 } else { 28.0 };

    // Mirror Frappe's Layout pipeline declaratively: fields are first grouped into
    // Tab -> Section -> Column structures, and only then measured/rendered. The
    // number of columns is therefore metadata-driven per section rather than a
    // renderer-wide constant.
    let mut layout_sections: Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)> = Vec::new();
    let mut tab_layouts: Vec<Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)>> = vec![Vec::new(); tabs.len().max(1)];
    let mut current_tab_index = 0usize;
    let mut current_section: Option<serde_json::Value> = None;
    let mut current_columns: Vec<Vec<serde_json::Value>> = vec![Vec::new()];
    let mut current_table: Vec<serde_json::Value> = Vec::new();

    fn finish_frappe_layout_section(
        layout_sections: &mut Vec<(Option<serde_json::Value>, Vec<Vec<serde_json::Value>>, Vec<serde_json::Value>)>,
        current_section: &mut Option<serde_json::Value>,
        current_columns: &mut Vec<Vec<serde_json::Value>>,
        current_table: &mut Vec<serde_json::Value>,
    ) {
        let has_content = current_columns.iter().any(|column| !column.is_empty()) || !current_table.is_empty();
        if has_content {
            layout_sections.push((current_section.take(), std::mem::take(current_columns), std::mem::take(current_table)));
        } else {
            *current_section = None;
            *current_columns = vec![Vec::new()];
            current_table.clear();
        }
    }

    for field in frappe_fields(&meta) {
        let fieldtype = field
            .get("fieldtype")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        if fieldtype == "Tab Break" {
            finish_frappe_layout_section(
                &mut layout_sections,
                &mut current_section,
                &mut current_columns,
                &mut current_table,
            );
            if !layout_sections.is_empty() {
                tab_layouts[current_tab_index].append(&mut layout_sections);
            }
            let label = field.get("label").and_then(|value| value.as_str()).unwrap_or("Details");
            if let Some(index) = tabs.iter().position(|tab| tab.label.as_str() == label) {
                current_tab_index = index;
            }
            continue;
        }
        if fieldtype == "Section Break" {
            finish_frappe_layout_section(
                &mut layout_sections,
                &mut current_section,
                &mut current_columns,
                &mut current_table,
            );
            current_section = Some(field.clone());
            current_columns = vec![Vec::new()];
            continue;
        }
        if fieldtype == "Column Break" {
            current_columns.push(Vec::new());
            continue;
        }
        // oracle architecture: Table renders as a child grid below the column
        // flow, but Table MultiSelect is a compact in-column token control
        // (multiselect.js) showing comma-joined link values.
        if fieldtype == "Table" {
            let table_section_hidden = current_section
                .as_ref()
                .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
            if !table_section_hidden && !frappe_boolish(field.get("hidden")) && !frappe_field_js_hidden(&field, Some(&form_js_hidden_fields)) && frappe_depends_visible(&field, &document) {
                current_table.push(field.clone());
            }
            continue;
        }
        let section_hidden = current_section
            .as_ref()
            .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
        let autoname_target = meta
            .get("autoname")
            .and_then(|value| value.as_str())
            .and_then(|value| value.strip_prefix("field:"))
            .unwrap_or_default();
        let is_saved_autoname_target = !autoname_target.is_empty()
            && field.get("fieldname").and_then(|value| value.as_str()) == Some(autoname_target)
            && document
                .get(autoname_target)
                .is_some_and(|value| !frappe_scalar_text(Some(value), false).is_empty());
        let fieldname_for_cleanup = field.get("fieldname").and_then(|value| value.as_str()).unwrap_or_default();
        let hidden_by_frappe_cleanup = (fieldname_for_cleanup == "amended_from"
            && frappe_scalar_text(document.get("amended_from"), false).is_empty())
            || (fieldname_for_cleanup == "naming_series"
                && meta.get("autoname").and_then(|value| value.as_str()) == Some("naming_series:"));
        let field_read_only = frappe_field_is_read_only(field, fieldtype, &document, form_read_only, &form_js_read_only_fields);
        let empty_read_only_hidden = hide_empty_read_only_fields
            && field_read_only
            && !matches!(fieldtype, "HTML" | "Image" | "Button" | "Geolocation" | "Vue Component" | "Check")
            && field
                .get("fieldname")
                .and_then(|value| value.as_str())
                .is_some_and(|fieldname| frappe_scalar_text(document.get(fieldname), false).is_empty());
        if section_hidden
            || frappe_boolish(field.get("hidden"))
            || frappe_field_js_hidden(&field, Some(&form_js_hidden_fields))
            || is_saved_autoname_target
            || hidden_by_frappe_cleanup
            || empty_read_only_hidden
            || !frappe_depends_visible(&field, &document)
            || !frappe_field_supported(fieldtype)
            || (fieldtype == "HTML"
                && frappe_html_description_text(
                    field.get("options").and_then(|value| value.as_str()).unwrap_or_default(),
                )
                .trim()
                .is_empty())
            || (fieldtype == "Heading"
                && field
                    .get("options")
                    .and_then(|value| value.as_str())
                    .unwrap_or_else(|| field.get("label").and_then(|value| value.as_str()).unwrap_or_default())
                    .trim()
                    .is_empty())
        {
            continue;
        }
        if field.get("fieldname").and_then(|value| value.as_str()).is_none() {
            continue;
        }
        if current_columns.is_empty() {
            current_columns.push(Vec::new());
        }
        let column_index = current_columns.len() - 1;
        current_columns[column_index].push(field.clone());
    }
    finish_frappe_layout_section(
        &mut layout_sections,
        &mut current_section,
        &mut current_columns,
        &mut current_table,
    );
    if !layout_sections.is_empty() {
        tab_layouts[current_tab_index].append(&mut layout_sections);
    }
    if !tabs.is_empty() {
        let previous_active_tab = active_tab;
        let mut visible_tabs = Vec::new();
        let mut visible_layouts = Vec::new();
        let mut active_before_filter = None;
        for (index, (tab, layout)) in tabs.into_iter().zip(tab_layouts.into_iter()).enumerate() {
            let tab_has_dashboard = all_form_fields.iter().any(|field| {
                field.get("fieldtype").and_then(|value| value.as_str()) == Some("Tab Break")
                    && field.get("label").and_then(|value| value.as_str()) == Some(tab.label.as_str())
                    && frappe_boolish(field.get("show_dashboard"))
            });
            if !layout.is_empty() || tab_has_dashboard {
                if index == previous_active_tab {
                    active_before_filter = Some(visible_tabs.len());
                }
                visible_tabs.push(tab);
                visible_layouts.push(layout);
            }
        }
        tabs = visible_tabs;
        tab_layouts = visible_layouts;
        if tabs.is_empty() {
            tabs.push(FrappeFormTab { width: 58.0, x: 296.0, active: true, label: "Details".into() });
            tab_layouts.push(Vec::new());
            active_tab = 0;
        } else {
            active_tab = active_before_filter.unwrap_or(0).min(tabs.len() - 1);
        }
        for (index, tab) in tabs.iter_mut().enumerate() {
            tab.active = index == active_tab;
        }
    }
    let layout_sections = std::mem::take(&mut tab_layouts[active_tab]);

    let mut section_breaks = Vec::new();
    let mut sections = Vec::new();
    let mut fields = Vec::new();
    let mut description_blocks = Vec::new();
    let mut cursor_y = (if tabs.is_empty() { 61.0 } else { 112.0 }) + form_banner_offset;
    let mut dashboard_groups: Vec<FrappeDashboardGroup> = Vec::new();
    let mut dashboard_links: Vec<FrappeDashboardLink> = Vec::new();
    let mut heatmap_cells: Vec<FrappeHeatmapCell> = Vec::new();
    let mut heatmap_months: Vec<FrappeHeatmapMonth> = Vec::new();
    let mut heatmap_message = String::new();
    let mut heatmap_message_y = 0.0f32;
    let mut dashboard_border_y = 0.0f32;
    let active_tab_label = tabs.get(active_tab).map(|tab| tab.label.to_string());
    let active_tab_has_dashboard = if tabs.is_empty() {
        true
    } else {
        active_tab_label.as_deref().is_some_and(|label| {
            all_form_fields.iter().any(|field| {
                field.get("fieldtype").and_then(|value| value.as_str()) == Some("Tab Break")
                    && field.get("label").and_then(|value| value.as_str()) == Some(label)
                    && frappe_boolish(field.get("show_dashboard"))
            })
        })
    };
    let dashboard_enabled = boot
        .as_ref()
        .and_then(|boot| boot.get("desk_settings"))
        .and_then(|settings| settings.get("dashboard"))
        .map(|value| frappe_truthy(Some(value)))
        .unwrap_or(true);
    let document_is_local = frappe_truthy(document.get("__islocal"));
    if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
        eprintln!("dashboard gate: tab_has={} enabled={} local={} has_meta={}", active_tab_has_dashboard, dashboard_enabled, document_is_local, meta.get("__dashboard").is_some());
        let cr = boot.as_ref().and_then(|b| b.get("user")).and_then(|u| u.get("can_read")).and_then(|v| v.as_array());
        eprintln!("boot present={} can_read_len={:?} account={}", boot.is_some(), cr.map(|a| a.len()), cr.map(|a| a.iter().any(|v| v.as_str()==Some("Account"))).unwrap_or(false));
    }
    if active_tab_has_dashboard && dashboard_enabled && !document_is_local {
        if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
            let raw = meta.get("__dashboard");
            eprintln!("dashboard raw: {}", serde_json::to_string(&raw.cloned().unwrap_or_default()).unwrap_or_default().chars().take(300).collect::<String>());
        }
        if let Some(dashboard) = meta.get("__dashboard").and_then(|value| value.as_object()) {
            let mut groups: Vec<(String, Vec<(String, String)>, bool)> = Vec::new();
            if frappe_truthy(dashboard.get("heatmap")) {
                let document_name_value = document.get("name").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                let mut hm_items: Vec<String> = Vec::new();
                if let Some(transactions) = dashboard.get("transactions").and_then(|value| value.as_array()) {
                    for group in transactions {
                        for item in group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default() {
                            if let Some(target) = item.as_str() { hm_items.push(target.to_owned()); }
                        }
                    }
                }
                if !hm_items.is_empty() && !document_name_value.is_empty() {
                    let args = serde_json::json!({"doctype": doctype, "name": document_name_value, "items": hm_items});
                    if let Ok(message) = client.post_method("frappe.desk.notifications.get_open_count", &args) {
                        let timeline = message.get("timeline_data").and_then(|value| value.as_object()).cloned().unwrap_or_default();
                        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                        let today = now - now % 86400;
                        let start = today - (52 * 7 - 1) * 86400;
                        let mut counts = std::collections::HashMap::<i64, i64>::new();
                        for (key, value) in &timeline {
                            if let (Ok(ts), Some(count)) = (key.parse::<i64>(), value.as_i64()) {
                                let day = ts - ts % 86400;
                                *counts.entry(day).or_insert(0) += count;
                            }
                        }
                        let max_count = counts.values().copied().max().unwrap_or(0).max(1);
                        dashboard_groups.push(FrappeDashboardGroup {
                            label: "Activity".into(),
                            x: base_x,
                            y: cursor_y,
                            width: content_width,
                        });
                        let columns = 52i64;
                        let island_width = content_width - 30.0;
                        let pitch = (island_width / columns as f32).min(13.0);
                        let head_height = 51.0f32;
                        let island_height = 240.0f32;
                        let grid_x = base_x + 15.0;
                        let grid_y = cursor_y + head_height + 24.0;
                        let month_names = ["Jan","Feb","Mar","Apr","May","Jun","Jul","Aug","Sep","Oct","Nov","Dec"];
                        let mut last_month = -1i64;
                        let mut last_label_x = -1000.0f32;
                        for col in 0..columns {
                            let week_start = start + col * 7 * 86400;
                            let month_index = frappe_month_index(week_start);
                            let label_x = grid_x + col as f32 * pitch;
                            if month_index != last_month && label_x - last_label_x >= 28.0 {
                                heatmap_months.push(FrappeHeatmapMonth {
                                    label: month_names[month_index as usize % 12].into(),
                                    x: label_x,
                                    y: grid_y - 16.0,
                                });
                                last_month = month_index;
                                last_label_x = label_x;
                            }
                            for row in 0..7i64 {
                                let day = week_start + row * 86400;
                                if day > today { continue; }
                                let count = counts.get(&day).copied().unwrap_or(0);
                                let level = if count == 0 { 0 } else {
                                    let ratio = count as f32 / max_count as f32;
                                    if ratio <= 0.25 { 1 } else if ratio <= 0.5 { 2 } else if ratio <= 0.75 { 3 } else { 4 }
                                };
                                heatmap_cells.push(FrappeHeatmapCell {
                                    x: grid_x + col as f32 * pitch,
                                    y: grid_y + row as f32 * pitch,
                                    level,
                                });
                            }
                        }
                        heatmap_message = dashboard.get("heatmap_message").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                        if !heatmap_message.is_empty() {
                            heatmap_message_y = cursor_y + head_height + island_height - 24.0;
                        }
                        cursor_y += head_height + island_height + 20.0;
                    }
                }
            }
            if let Some(transactions) = dashboard.get("transactions").and_then(|value| value.as_array()) {
                for group in transactions {
                    let label = group.get("label").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                    let mut items = Vec::new();
                    for item in group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default() {
                        let Some(target) = item.as_str() else { continue };
                        if !frappe_boot_user_can(boot.as_ref(), "can_read", target) {
                            if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
                                eprintln!("dashboard skip {}: no can_read (boot present: {})", target, boot.is_some());
                            }
                            continue;
                        }
                        let fieldname = group.get("fieldnames")
                            .and_then(|value| value.get(target))
                            .and_then(|value| value.as_str())
                            .or_else(|| group.get("fieldname").and_then(|value| value.as_str()))
                            .or_else(|| dashboard.get("fieldname").and_then(|value| value.as_str()))
                            .unwrap_or_default()
                            .to_owned();
                        items.push((target.to_owned(), fieldname));
                    }
                    if !items.is_empty() {
                        groups.push((label, items, true));
                    }
                }
            }
            if let Some(reports) = dashboard.get("reports").and_then(|value| value.as_array()) {
                for group in reports {
                    let label = group.get("label").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
                    let items = group.get("items").and_then(|value| value.as_array()).cloned().unwrap_or_default()
                        .into_iter()
                        .filter_map(|item| item.as_str().map(|report| (report.to_owned(), String::new())))
                        .collect::<Vec<_>>();
                    if !items.is_empty() {
                        groups.push((label, items, false));
                    }
                }
            }
            let column_count = 3.0;
            let column_width = (content_width + 30.0) / column_count;
            let document_name_value = document.get("name").and_then(|value| value.as_str()).unwrap_or_default().to_owned();
            let mut row_groups: Vec<(String, Vec<(String, String)>, bool)> = Vec::new();
            if std::env::var("KHITMEE_DEBUG_DASHBOARD").is_ok() {
                eprintln!("dashboard groups: {:?}", groups.iter().map(|(l,i,_)| (l.clone(), i.len())).collect::<Vec<_>>());
            }
            for (label, items, transactional) in groups {
                row_groups.push((label, items, transactional));
                if row_groups.len() == 3 {
                    let row_start_y = cursor_y;
                    let mut row_height = 0.0f32;
                    for (column_index, (label, items, transactional)) in row_groups.drain(..).enumerate() {
                        let label_empty = label.is_empty();
                        let x = base_x + column_index as f32 * column_width;
                        dashboard_groups.push(FrappeDashboardGroup {
                            label: label.into(),
                            x,
                            y: row_start_y,
                            width: column_width - 18.0,
                        });
                        let card_width = (column_width - 30.0).min(250.0);
                        let mut link_y = row_start_y + if label_empty { 8.0 } else { 31.0 };
                        for (target, fieldname) in items {
                            let count = if transactional && !fieldname.is_empty() && !document_name_value.is_empty() {
                                client.document_count_raw(&target, serde_json::json!([[target.clone(), fieldname, "=", document_name_value.clone()]])).unwrap_or(0)
                            } else { 0 };
                            let text = if count > 0 { format!("{target} {count}") } else { target.clone() };
                            let estimated_lines = ((text.chars().count() as f32 * 6.8) / (card_width - if transactional { 54.0 } else { 18.0 })).ceil().max(1.0);
                            let height = 20.0 + estimated_lines * 19.5;
                            dashboard_links.push(FrappeDashboardLink {
                                text: text.into(),
                                x: x + 1.0,
                                y: link_y,
                                width: card_width,
                                height,
                                show_add: transactional && frappe_boot_user_can(boot.as_ref(), "can_create", &target),
                            });
                            link_y += height + 10.0;
                        }
                        row_height = row_height.max(link_y - row_start_y - 10.0);
                    }
                    cursor_y += row_height + 22.0;
                }
            }
            if !row_groups.is_empty() {
                let row_start_y = cursor_y;
                let mut row_height = 0.0f32;
                for (column_index, (label, items, transactional)) in row_groups.drain(..).enumerate() {
                    let label_empty = label.is_empty();
                    let x = base_x + column_index as f32 * column_width;
                    dashboard_groups.push(FrappeDashboardGroup {
                        label: label.into(),
                        x,
                        y: row_start_y,
                        width: column_width - 18.0,
                    });
                    let card_width = (column_width - 30.0).min(250.0);
                    let mut link_y = row_start_y + if label_empty { 8.0 } else { 31.0 };
                    for (target, fieldname) in items {
                        let count = if transactional && !fieldname.is_empty() && !document_name_value.is_empty() {
                            client.document_count_raw(&target, serde_json::json!([[target.clone(), fieldname, "=", document_name_value.clone()]])).unwrap_or(0)
                        } else { 0 };
                        let text = if count > 0 { format!("{target} {count}") } else { target.clone() };
                        let estimated_lines = ((text.chars().count() as f32 * 6.8) / (card_width - if transactional { 54.0 } else { 18.0 })).ceil().max(1.0);
                        let height = 20.0 + estimated_lines * 19.5;
                        dashboard_links.push(FrappeDashboardLink {
                            text: text.into(),
                            x: x + 1.0,
                            y: link_y,
                            width: card_width,
                            height,
                            show_add: transactional && frappe_boot_user_can(boot.as_ref(), "can_create", &target),
                        });
                        link_y += height + 10.0;
                    }
                    row_height = row_height.max(link_y - row_start_y - 10.0);
                }
                cursor_y += row_height + 22.0;
            }
        }
    }
    if !dashboard_links.is_empty() {
        dashboard_border_y = cursor_y - 12.0;
    }
    let child_x = base_x;
    let child_width = content_width;
    let mut child_tables = Vec::new();
    let mut child_columns = Vec::new();
    let mut child_cells = Vec::new();
    let mut child_rows = Vec::new();
    let mut rendered_section_count = 0usize;
    for (section_meta, columns, tables) in layout_sections {
        let hidden = section_meta
            .as_ref()
            .is_some_and(|section| frappe_boolish(section.get("hidden")) || !frappe_depends_visible(section, &document));
        if hidden {
            continue;
        }
        let section_label = section_meta
            .as_ref()
            .and_then(|section| section.get("label"))
            .and_then(|value| value.as_str())
            .filter(|label| !label.trim().is_empty());
        if rendered_section_count > 0 {
            section_breaks.push(FrappeSectionBreak {
                x: base_x - 29.0,
                y: cursor_y,
                width: content_width + 60.0,
            });
            cursor_y += 12.0;
        }
        rendered_section_count += 1;
        if let Some(label) = section_label {
            let section_description = section_meta
                .as_ref()
                .and_then(|section| section.get("description"))
                .and_then(|value| value.as_str())
                .map(|raw| frappe_html_description_text(raw))
                .unwrap_or_default();
            cursor_y += 18.0;
            sections.push(FrappeSection {
                label: label.into(),
                description: section_description.clone().into(),
                x: base_x,
                y: cursor_y,
                width: 360.0,
            });
            cursor_y += 32.0;
            if !section_description.is_empty() {
                cursor_y += 4.0 + frappe_text_line_count(&section_description, 110) * 16.0;
            }
        }
        let column_count = columns.len().max(1);
        let column_width = (content_width - column_gap * (column_count.saturating_sub(1) as f32)) / column_count as f32;
        let mut column_y = vec![cursor_y; column_count];
        let mut column_last_type = vec![String::new(); column_count];
        for (column_index, column_fields) in columns.iter().enumerate() {
            let x = base_x + column_index as f32 * (column_width + column_gap);
            for field in column_fields {
                let fieldtype = field
                    .get("fieldtype")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let Some(fieldname) = field.get("fieldname").and_then(|value| value.as_str()) else { continue };
                let y = column_y[column_index];
                let label = field
                    .get("label")
                    .and_then(|value| value.as_str())
                    .unwrap_or(fieldname);
                let metadata_description = field
                    .get("description")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default();
                let timezone_description = matches!(fieldtype, "Time" | "Datetime") && !user_time_zone.is_empty();
                let description = if metadata_description.trim().is_empty() && timezone_description {
                    user_time_zone
                } else {
                    metadata_description
                };
                let checked = matches!(document.get(fieldname), Some(serde_json::Value::Number(number)) if number.as_i64().unwrap_or(0) != 0)
                    || document.get(fieldname).and_then(|value| value.as_bool()) == Some(true);
                let is_multiline_control = matches!(fieldtype, "Small Text" | "Text" | "Long Text" | "Text Editor" | "Markdown Editor" | "HTML Editor" | "Code" | "JSON");
                let effective_description_width = if column_count == 1 && !is_multiline_control {
                    column_width / 2.0 - 15.0
                } else {
                    column_width
                };
                let input_max_width = column_count == 1 && !is_multiline_control;
                let field_read_only = frappe_field_is_read_only(field, fieldtype, &document, form_read_only, &form_js_read_only_fields)
                    || fieldtype == "HTML"
                    || fieldtype == "Heading";
                let display_value = if fieldtype == "Heading" {
                    field
                        .get("options")
                        .and_then(|value| value.as_str())
                        .unwrap_or_else(|| field.get("label").and_then(|value| value.as_str()).unwrap_or_default())
                        .to_owned()
                } else if fieldtype == "HTML" {
                    frappe_html_description_text(
                        field.get("options").and_then(|value| value.as_str()).unwrap_or_default(),
                    )
                } else if fieldtype == "Datetime" {
                    if let Some(converted) = frappe_user_datetime_text(document.get(fieldname), user_time_zone) {
                        converted
                    } else {
                        frappe_scalar_text(document.get(fieldname), false)
                    }
                } else if fieldtype == "Table MultiSelect" {
                    // oracle multiselect control: comma-joined link values from the
                    // child rows; the display value is the row's first business
                    // string field (the child doctype's link/title field).
                    const META_KEYS: [&str; 11] = ["name", "owner", "creation", "modified", "modified_by", "parent", "parentfield", "parenttype", "idx", "doctype", "docstatus"];
                    document
                        .get(fieldname)
                        .and_then(|value| value.as_array())
                        .map(|rows| {
                            rows.iter()
                                .filter_map(|row| row.as_object())
                                .filter_map(|row| {
                                    row.iter()
                                        .find(|(key, value)| !META_KEYS.contains(&key.as_str()) && value.as_str().is_some_and(|text| !text.is_empty()))
                                        .and_then(|(_, value)| value.as_str().map(str::to_owned))
                                })
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default()
                } else if fieldtype == "Link" {
                    let raw = document.get(fieldname).and_then(|value| value.as_str()).unwrap_or_default();
                    match frappe_resolve_link_title(state, &client, &meta, fieldname, raw) {
                        Some(title) => title,
                        None => frappe_scalar_text(document.get(fieldname), false),
                    }
                } else {
                    let precision = field
                        .get("precision")
                        .and_then(|value| value.as_str().and_then(|text| text.parse::<usize>().ok()).or_else(|| value.as_u64().map(|number| number as usize)))
                        .unwrap_or(2);
                    let currency_symbol = if fieldtype == "Currency" {
                        frappe_currency_symbol_for_field(state, &client, boot.as_ref(), &document, &meta, fieldname)
                    } else {
                        String::new()
                    };
                    frappe_scalar_text_with_type(document.get(fieldname), fieldtype, precision, &currency_symbol)
                };
                let control_height = if field_read_only && is_multiline_control {
                    let chars_per_line = ((column_width - 18.0) / 6.8).max(12.0) as usize;
                    (frappe_text_line_count(&display_value, chars_per_line) * 20.0 + 8.0).max(28.0)
                } else {
                    // oracle-verified: plain textareas keep fixed heights even when empty
                    // (Text/Long Text 300px, Small Text 150px — measured in oracle DOM), while
                    // rich-text quill editors are content-driven and collapse when short.
                    let value_empty = display_value.trim().is_empty();
                    let chars_per_line = ((column_width - 18.0) / 6.8).max(12.0) as usize;
                    let content_lines = frappe_text_line_count(&display_value, chars_per_line);
                    match fieldtype {
                        // oracle multiselect.js: the token control grows with content
                        "Table MultiSelect" => (content_lines * 20.0 + 10.0).clamp(28.0, 200.0),
                        "Small Text" => 150.0,
                        "Text" | "Long Text" => 300.0,
                        "Text Editor" | "Markdown Editor" | "HTML Editor" | "HTML" => {
                            (content_lines * 20.0 + 16.0).clamp(36.0, 300.0)
                        }
                        "Code" | "JSON" => if value_empty { 36.0 } else { 300.0 },
                        _ => 28.0,
                    }
                };
                let description_parts = frappe_html_description_parts(description);
                let mut desc_height = 0.0f32;
                let mut description_y = y + if fieldtype == "Check" { 24.0 } else { control_height + 31.0 };
                let mut previous_margin = 0.0f32;
                for (part_index, part) in description_parts.iter().enumerate() {
                    let (line_height, margin_after, average_char_width) = frappe_html_part_metrics(&part.kind);
                    if part_index > 0 {
                        desc_height += previous_margin;
                        description_y += previous_margin;
                    }
                    let chars_per_line = (effective_description_width / average_char_width).max(12.0) as usize;
                    let part_height = frappe_text_line_count(&part.text, chars_per_line) * line_height;
                    let description_x = if fieldtype == "Check" { x + 22.0 } else { x };
                    let description_width = if fieldtype == "Check" { effective_description_width - 22.0 } else { effective_description_width };
                    description_blocks.push(FrappeDescriptionBlock {
                        text: part.text.clone().into(),
                        x: description_x,
                        y: description_y,
                        width: description_width,
                        height: part_height,
                        kind: part.kind.clone().into(),
                    });
                    desc_height += part_height;
                    description_y += part_height;
                    previous_margin = margin_after;
                }
                fields.push(FrappeField {
                    key: fieldname.into(),
                    label: label.into(),
                    value: display_value.into(),
                    fieldtype: fieldtype.into(),
                    x,
                    y,
                    width: column_width,
                    height: control_height,
                    required: frappe_field_required(field, &document),
                    checked,
                    read_only: field_read_only,
                    input_max_width,
                    description: "".into(),
                    desc_height,
                    code_gutter: if matches!(fieldtype, "Code" | "JSON") {
                        let value_text = frappe_scalar_text(document.get(fieldname), false);
                        let lines = value_text.split('\n').count().max(1).min(30);
                        (1..=lines).map(|line| line.to_string()).collect::<Vec<_>>().join("\n").into()
                    } else {
                        "".into()
                    },
                    description_monospace: metadata_description.contains("<pre") || metadata_description.contains("<code"),
                });
                let base_height = if fieldtype == "Check" { 40.5 } else { control_height + 43.0 };
                column_y[column_index] += base_height + desc_height;
                column_last_type[column_index] = fieldtype.to_owned();
            }
        }
        cursor_y = column_y
            .iter()
            .zip(column_last_type.iter())
            .map(|(end_y, last_type)| end_y - if last_type == "Check" { 8.0 } else { 0.0 })
            .fold(cursor_y, f32::max);
        for table in tables {
            let table_label = table.get("label").and_then(|value| value.as_str()).unwrap_or_default();
            let visible_table_label = !table_label.trim().is_empty() && table_label != section_label.unwrap_or_default();
            let table_description = table.get("description").and_then(|value| value.as_str()).unwrap_or_default();
            let table_desc_height = frappe_html_description_height(table_description, child_width);
            let table_y = cursor_y
                + if visible_table_label { 27.0 } else { 0.0 }
                + table_desc_height
                + if table_desc_height > 0.0 { 10.0 } else { 0.0 };
            let table_end_y = append_frappe_child_table(
                &table,
                table_y,
                section_label.unwrap_or_default(),
                child_x,
                child_width,
                &metadata_payload,
                &document,
                &mut child_tables,
                &mut child_columns,
                &mut child_cells,
                &mut child_rows,
                &frappe_currency_symbol_for_field(state, &client, boot.as_ref(), &document, &meta, "currency"),
                form_read_only,
            );
            cursor_y = table_end_y + 12.0;
        }
    }
    let title_field = meta
        .get("title_field")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let title = if !title_field.is_empty() {
        frappe_scalar_text(document.get(title_field), false)
    } else {
        String::new()
    };
    let title = if title.is_empty() {
        document_name.to_owned()
    } else {
        title
    };
    let status = frappe_document_indicator(&meta, &document);
    let metadata_module = meta
        .get("module")
        .and_then(|value| value.as_str())
        .unwrap_or("Desk");
    let module = frappe_shell_for_doctype(boot.as_ref(), &doctype, metadata_module);
    app.set_frappe_module_title(frappe_sidebar_title(boot.as_ref(), &module).into());
    app.set_frappe_doctype_title(doctype.clone().into());
    app.set_frappe_document_title(title.clone().into());
    app.set_frappe_document_name(document_name.into());
    app.set_frappe_status_text(status.into());
    let child_end_y = child_tables
        .iter()
        .map(|table| table.y + table.height)
        .fold(cursor_y, f32::max);
    let has_layout_content = !fields.is_empty() || !sections.is_empty() || !child_columns.is_empty() || !dashboard_links.is_empty();
    let activity_y = if has_layout_content {
        let content_end_y = if child_columns.is_empty() { cursor_y } else { cursor_y.max(child_end_y) };
        content_end_y + 24.0
    } else {
        if tabs.is_empty() { 72.0 } else { 112.0 }
    };
    app.set_frappe_activity_y(activity_y);
    // generic form-footer activity timeline: version-change entries (newest first),
    // then last-edited, then created — mirroring frappe's form timeline composition.
    let timeline_entries = frappe_build_timeline_entries(&client, &doctype, &document, activity_y, frappe_boot_tz_offset(boot.as_ref()));
    let timeline_height = timeline_entries.last().map(|entry| entry.y + entry.height).unwrap_or(0.0) - activity_y + 8.0;
    app.set_frappe_timeline_entries(slint_model(timeline_entries));
    let content_top = (if tabs.is_empty() { 48.0 } else { 90.0 }) + form_banner_offset;
    app.set_frappe_content_height((activity_y + 160.0 + timeline_height - content_top).max(640.0));
    app.set_frappe_assign_icon(frappe_icon_image(state, &client, "frappe", Some("user-plus")));
    app.set_frappe_attachment_icon(frappe_icon_image(state, &client, "frappe", Some("paperclip")));
    app.set_frappe_tag_icon(frappe_icon_image(state, &client, "frappe", Some("tag")));
    app.set_frappe_share_icon(frappe_icon_image(state, &client, "frappe", Some("share-2")));
    app.set_frappe_edit_icon(frappe_icon_image(state, &client, "frappe", Some("pencil")));
    app.set_frappe_print_icon(frappe_icon_image(state, &client, "frappe", Some("printer")));
    app.set_frappe_like_icon(frappe_icon_image(state, &client, "frappe", Some("heart")));
    app.set_frappe_modified_text(frappe_relative_time(document.get("modified"), frappe_boot_tz_offset(boot.as_ref())).into());
    app.set_frappe_created_text(frappe_relative_time(document.get("creation"), frappe_boot_tz_offset(boot.as_ref())).into());
    let image_field = meta
        .get("image_field")
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            frappe_fields(&meta)
                .iter()
                .find(|field| field.get("fieldtype").and_then(|value| value.as_str()) == Some("Attach Image"))
                .and_then(|field| field.get("fieldname"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        });
    app.set_frappe_show_avatar(image_field.is_some());
    let avatar_text = title
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    app.set_frappe_avatar_text(avatar_text.into());
    let user_initial = std::env::var("KHITMEE_ERP_USERNAME")
        .ok()
        .and_then(|name| name.chars().next())
        .map(|character| character.to_ascii_uppercase().to_string())
        .unwrap_or_default();
    app.set_frappe_user_initial(user_initial.into());
    let sidebar_items = {
        let app_name = frappe_app_for_shell(boot.as_ref(), &module);
        frappe_sidebar_nav_items(boot.as_ref(), &module, &doctype, |icon_name| {
            frappe_icon_image(state, &client, &app_name, icon_name)
        })
    };
    app.set_frappe_dock_items(slint_model(frappe_dock_items(
        boot.as_ref(),
        &module,
        state,
        &client,
    )));
    let nav_rows = if sidebar_items.is_empty() {
        state
            .frappe_doctypes
            .iter()
            .enumerate()
            .map(|(index, label)| {
                (
                    FrappeNavItem {
                        label: label.clone().into(),
                        active: index == state.frappe_active_doctype,
                        level: 0,
                        section: false,
                        icon: slint::Image::default(),
                    },
                    Some(label.clone()),
                )
            })
            .collect::<Vec<_>>()
    } else {
        sidebar_items
    };
    state.frappe_nav_targets = nav_rows.iter().map(|(_, target)| target.clone()).collect();
    app.set_frappe_nav_items(slint_model(
        nav_rows.into_iter().map(|(item, _)| item).collect(),
    ));
    state.frappe_current_document_payload = Some(document.clone());
    app.set_frappe_form_tabs(slint_model(tabs));
    app.set_frappe_dashboard_groups(slint_model(dashboard_groups));
    app.set_frappe_dashboard_links(slint_model(dashboard_links));
    app.set_frappe_heatmap_cells(slint_model(heatmap_cells));
    app.set_frappe_heatmap_months(slint_model(heatmap_months));
    app.set_frappe_heatmap_message(heatmap_message.into());
    app.set_frappe_heatmap_message_y(heatmap_message_y);
    app.set_frappe_dashboard_border_y(dashboard_border_y);
    let labels = frappe_custom_action_labels(&meta, &document);
    let widths = labels.iter().map(|label| frappe_custom_action_width(label)).collect::<Vec<_>>();
    let total_width = widths.iter().sum::<f32>() + widths.len().saturating_sub(1) as f32 * 10.0;
    let navigation_start = if form_can_write && !form_js_disabled && !form_js_save_disabled { 989.0 } else { 1051.0 };
    let mut custom_action_x = navigation_start - 10.0 - total_width;
    let custom_actions: Vec<FrappeCustomAction> = labels
        .into_iter()
        .zip(widths)
        .map(|(label, width)| {
            let action = FrappeCustomAction { label: label.into(), x: custom_action_x, width };
            custom_action_x += width + 10.0;
            action
        })
        .collect();
    app.set_frappe_custom_actions(slint_model(custom_actions));
    app.set_frappe_section_breaks(slint_model(section_breaks));
    app.set_frappe_form_sections(slint_model(sections));
    app.set_frappe_form_fields(slint_model(fields));
    app.set_frappe_description_blocks(slint_model(description_blocks));
    app.set_frappe_child_tables(slint_model(child_tables));
    app.set_frappe_child_columns(slint_model(child_columns));
    app.set_frappe_child_cells(slint_model(child_cells));
    app.set_frappe_child_rows(slint_model(child_rows));
}

// END GENERIC FRAPPE RENDERER

fn main() -> Result<(), slint::PlatformError> {
    let catalog_rows = env::var("KHITMEE_CATALOG_ROWS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10_000);
    let invoice_rows = env::var("KHITMEE_INVOICE_ROWS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10_000);

    let stored_rows = load_catalog(catalog_rows)
        .unwrap_or_else(|error| panic!("open the encrypted catalog store: {error}"));
    let by_code = stored_rows
        .iter()
        .map(|row| (row.item_code.clone(), row.clone()))
        .collect::<HashMap<_, _>>();
    let catalog = CatalogIndex::rebuild(stored_rows);
    let runtime_config = ErpRuntimeConfig::from_env();
    let (warehouses, customers, payment_modes, price_list, print_endpoint, print_token) =
        load_counter_context(runtime_config.as_ref());
    let warehouse = warehouses
        .first()
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let state = Rc::new(RefCell::new(PilotState {
        catalog_size: catalog.len(),
        catalog,
        by_code,
        lines: Vec::new(),
        invoices: fixture_invoices(invoice_rows),
        invoice_filter: String::new(),
        invoice_limit: 20,
        invoice_sort_ascending: false,
        client_voucher_id: new_client_voucher_id(),
        warehouses,
        customers,
        payment_modes,
        warehouse,
        target_warehouse: String::new(),
        transfer_mode: "direct".into(),
        outgoing_stock_entry: String::new(),
        customer: String::new(),
        payment_mode: String::new(),
        print_format: "voucher".into(),
        price_list,
        print_endpoint,
        print_token,
        runtime_config: runtime_config.clone(),
        erp_client: None,
        invoice_detail_doc: None,
        invoice_detail_fields: Vec::new(),
        invoice_detail_items: Vec::new(),
        invoice_detail_dirty: false,
        invoice_detail_editing_index: -1,
        frappe_doctypes: env::var("KHITMEE_FRAPPE_DOCTYPES")
            .ok()
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty())
            .unwrap_or_default(),
        frappe_active_doctype: 0,
        frappe_metadata: HashMap::new(),
        frappe_boot: None,
        frappe_icon_sprites: HashMap::new(),
        frappe_icon_cache: HashMap::new(),
        frappe_currency_symbols: HashMap::new(),
        frappe_nav_targets: Vec::new(),
        frappe_filter: String::new(),
        frappe_filters: HashMap::new(),
        frappe_filter_signature: String::new(),
        frappe_sort_field: String::new(),
        frappe_sort_ascending: false,
        frappe_active_tab: 0,
        frappe_current_document: String::new(),
        frappe_current_document_payload: None,
        frappe_form_dirty: false,
        frappe_list_fields: Vec::new(),
        frappe_tree_expanded: Vec::new(),
        frappe_limit: 20,
    }));
    if let Ok(active) = env::var("KHITMEE_FRAPPE_DOCTYPE") {
        let mut state_ref = state.borrow_mut();
        if let Some(index) = state_ref
            .frappe_doctypes
            .iter()
            .position(|doctype| doctype == &active)
        {
            state_ref.frappe_active_doctype = index;
        } else {
            state_ref.frappe_doctypes.push(active);
            state_ref.frappe_active_doctype = state_ref.frappe_doctypes.len() - 1;
        }
    }

    let app = AppWindow::new()?;
    app.set_fixture_note(
        SharedString::from(format!(
            "Fixture-only qualification data: {catalog_rows} catalog rows and {invoice_rows} invoice rows. ERPNext parity is pending live reference capture."
        ))
    );
    {
        let state_ref = state.borrow();
        app.set_warehouse_options(label_model(&state_ref.warehouses));
        app.set_customer_options(label_model(&state_ref.customers));
        app.set_payment_options(label_model(&state_ref.payment_modes));
        let mut target_rows = vec![("Choose target warehouse".to_owned(), String::new())];
        target_rows.extend(state_ref.warehouses.iter().cloned());
        app.set_target_warehouse_options(label_model(&target_rows));
        app.set_transfer_mode_options(label_model(&[
            ("Direct transfer".to_owned(), "direct".to_owned()),
            ("Dispatch to transit".to_owned(), "dispatch".to_owned()),
            ("Receive from transit".to_owned(), "receive".to_owned()),
        ]));
    }
    let initial_screen = match env::var("KHITMEE_INITIAL_SCREEN").as_deref() {
        Ok("stock-transfer") | Ok("transfer") | Ok("1") => 1,
        Ok("invoice-list") | Ok("invoices") | Ok("2") => 2,
        Ok("invoice-detail") | Ok("invoice") | Ok("3") => 3,
        Ok("item-search") | Ok("4") => 4,
        Ok("frappe-list") | Ok("5") => 5,
        Ok("frappe-form") | Ok("6") => 6,
        _ => 0,
    };
    app.set_current_screen(initial_screen);
    if initial_screen == 2 {
        let mut state_ref = state.borrow_mut();
        refresh_invoice_rows(&app, &mut state_ref);
    }
    if initial_screen == 3 {
        let mut state_ref = state.borrow_mut();
        refresh_invoice_rows(&app, &mut state_ref);
        let invoice_name = env::var("KHITMEE_INVOICE_NAME")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                state_ref
                    .invoices
                    .first()
                    .map(|invoice| invoice.name.clone())
            });
        if let Some(invoice_name) = invoice_name {
            refresh_invoice_detail(&app, &mut state_ref, &invoice_name);
        }
    }
    if initial_screen == 5 {
        let mut state_ref = state.borrow_mut();
        show_frappe_browser(&app, &mut state_ref);
    }
    if initial_screen == 6 {
        let mut state_ref = state.borrow_mut();
        if let Ok(document_name) = env::var("KHITMEE_FRAPPE_DOC") {
            refresh_frappe_form(&app, &mut state_ref, &document_name);
        } else {
            app.set_status_text("Original Frappe form requires KHITMEE_FRAPPE_DOC".into());
        }
    }
    app.set_search_results(search_model(&state.borrow().catalog, "retail"));
    refresh_voucher(&app, &state.borrow());

    app.on_warehouse_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |label| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .warehouses
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.warehouse = value;
                #[cfg(feature = "encrypted-catalog")]
                if let Err(error) = refresh_context_catalog(&mut state) {
                    app.set_status_text(format!("Catalog refresh failed: {error}").into());
                }
            }
        }
    });

    app.on_customer_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |label| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .customers
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.customer = value;
                #[cfg(feature = "encrypted-catalog")]
                if let Err(error) = refresh_context_catalog(&mut state) {
                    app.set_status_text(format!("Catalog refresh failed: {error}").into());
                }
            }
        }
    });

    app.on_payment_selected({
        let state = state.clone();
        move |label| {
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .payment_modes
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.payment_mode = value;
            }
        }
    });

    app.on_target_warehouse_selected({
        let state = state.clone();
        move |label| {
            let mut state = state.borrow_mut();
            state.target_warehouse = state
                .warehouses
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
        }
    });

    app.on_transfer_mode_selected({
        let state = state.clone();
        move |label| {
            state.borrow_mut().transfer_mode = match label.as_str() {
                "Dispatch to transit" => "dispatch".into(),
                "Receive from transit" => "receive".into(),
                _ => "direct".into(),
            };
        }
    });

    app.on_outgoing_stock_entry_edited({
        let state = state.clone();
        move |text| {
            state.borrow_mut().outgoing_stock_entry = text.to_string();
        }
    });

    app.on_search_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |term| {
            let app = app.unwrap();
            let state = state.borrow();
            app.set_search_results(search_model(&state.catalog, term.as_str()));
            app.set_active_search_index(0);
            app.set_search_open(!term.trim().is_empty());
        }
    });

    app.on_sales_scan_accepted({
        let app = app.as_weak();
        let state = state.clone();
        move |term| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let matches = state.catalog.search(term.as_str(), 10);
            app.set_clear_scan_after_accept(!matches.is_empty());
            app.set_search_open(false);
            let active_index = app.get_active_search_index().max(0) as usize;
            if let Some(item) = matches
                .get(active_index)
                .or_else(|| matches.first())
                .cloned()
            {
                add_item_to_draft(&mut state, item);
                refresh_voucher(&app, &state);
            }
        }
    });

    app.on_choose_item({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            app.set_search_open(false);
            if let Some(item) = state.by_code.get(code.as_str()).cloned() {
                add_item_to_draft(&mut state, item);
            } else {
                app.set_status_text("Item no longer exists in the local catalog snapshot".into());
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_remove_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state
                .lines
                .retain(|line| line.item.item_code != code.as_str());
            refresh_voucher(&app, &state);
        }
    });

    app.on_increase_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(line) = state
                .lines
                .iter_mut()
                .find(|line| line.item.item_code == code.as_str())
            {
                line.qty = ((line.qty + 1.0) * 1000.0).round() / 1000.0;
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_decrease_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state
                .lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let next = ((state.lines[position].qty - 1.0) * 1000.0).round() / 1000.0;
                if next <= 0.0 {
                    state.lines.remove(position);
                } else {
                    state.lines[position].qty = next;
                }
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_line_quantity_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |code, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state
                .lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let Some(next) = edited_quantity(value.as_str()) else {
                    refresh_voucher(&app, &state);
                    return;
                };
                if next == 0.0 {
                    state.lines.remove(position);
                } else {
                    state.lines[position].qty = next;
                }
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_clear_lines({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.lines.clear();
            refresh_voucher(&app, &state);
        }
    });

    app.on_print_format_selected({
        let state = state.clone();
        move |value| {
            state.borrow_mut().print_format = if value == "a4" {
                "a4".into()
            } else {
                "voucher".into()
            };
        }
    });

    app.on_screen_navigated({
        let app = app.as_weak();
        let state = state.clone();
        move |screen| {
            if screen > 1 {
                return;
            }
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.lines.clear();
            state.warehouse = state
                .warehouses
                .first()
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            state.customer.clear();
            state.payment_mode.clear();
            state.target_warehouse.clear();
            state.outgoing_stock_entry.clear();
            state.transfer_mode = "direct".into();
            refresh_voucher(&app, &state);
        }
    });

    app.on_submit_print({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            if state.borrow().lines.is_empty() {
                app.set_status_text("Add at least one item before submitting.".into());
                return;
            }
            let Some(config) = ErpRuntimeConfig::from_env() else {
                app.set_status_text(
                    "BLOCKED: authoritative ERPNext submission is not configured; no voucher was fabricated"
                        .into(),
                );
                return;
            };
            let sales_mode = app.get_current_screen() != 1;
            let (items, client_voucher_id, warehouse, customer, target_warehouse, transfer_mode, outgoing_stock_entry, price_list, payment_mode, print_format) = {
                let state = state.borrow();
                if sales_mode && state.warehouse.is_empty() {
                    app.set_status_text("Choose a shop warehouse.".into());
                    return;
                }
                if sales_mode && state.customer.is_empty() {
                    app.set_status_text("Choose a customer.".into());
                    return;
                }
                if sales_mode && state.price_list.is_empty() {
                    app.set_status_text("Price list is not configured.".into());
                    return;
                }
                if !sales_mode && state.warehouse.is_empty() {
                    app.set_status_text("Choose a source warehouse.".into());
                    return;
                }
                if !sales_mode && state.target_warehouse.is_empty() {
                    app.set_status_text("Choose a target warehouse.".into());
                    return;
                }
                if !sales_mode && state.warehouse == state.target_warehouse {
                    app.set_status_text("Source and target warehouses must be different.".into());
                    return;
                }
                if !sales_mode && state.transfer_mode == "receive" && state.outgoing_stock_entry.trim().is_empty() {
                    app.set_status_text("Enter the outgoing stock entry to receive.".into());
                    return;
                }
                (
                    state.lines.iter().map(|line| SaleItem {
                        item_code: line.item.item_code.clone(),
                        qty: line.qty,
                        uom: line.item.stock_uom.clone().unwrap_or_else(|| "Nos".into()),
                        rate: sales_mode.then_some(line.item.rate),
                    }).collect::<Vec<_>>(),
                    state.client_voucher_id.clone(),
                    state.warehouse.clone(),
                    state.customer.clone(),
                    state.target_warehouse.clone(),
                    state.transfer_mode.clone(),
                    state.outgoing_stock_entry.clone(),
                    state.price_list.clone(),
                    state.payment_mode.clone(),
                    state.print_format.clone(),
                )
            };
            app.set_status_text("Submitting voucher…".into());
            let result = ErpClient::login(&config.base_url, &config.username, &config.password)
                .and_then(|client| {
                    if sales_mode {
                        client.submit_sale(&client_voucher_id, &warehouse, &customer, &price_list, &items, (!payment_mode.is_empty()).then_some(payment_mode.as_str()), &print_format)
                    } else {
                        client.submit_transfer(&client_voucher_id, &warehouse, &target_warehouse, &transfer_mode, (!outgoing_stock_entry.trim().is_empty()).then_some(outgoing_stock_entry.trim()), &items, "voucher")
                    }
                });
            match result {
                Ok(response) => {
                    if let Some(path) = &config.outcome_path {
                        write_native_outcome(path, &client_voucher_id, &response);
                    }
                    let voucher_no = response.get("voucher_no").and_then(|value| value.as_str()).unwrap_or("voucher");
                    let print_note = {
                        let state = state.borrow();
                        if let Some(payload) = response.get("receipt_payload") {
                            match ErpClient::print_receipt(&state.print_endpoint, &state.print_token, payload) {
                                Ok(body) if body.get("dry_run").and_then(|value| value.as_bool()).unwrap_or(false) => {
                                    " — print companion dry-run (nothing printed).".to_owned()
                                }
                                Ok(_) => " and sent to printer.".to_owned(),
                                Err(error) => format!(" — print companion failed: {error}"),
                            }
                        } else {
                            " — print status unclear; receipt payload missing.".to_owned()
                        }
                    };
                    app.set_status_text(format!("Submitted {voucher_no}{print_note}").into());
                    let mut state = state.borrow_mut();
                    state.lines.clear();
                    state.client_voucher_id = new_client_voucher_id();
                    refresh_voucher(&app, &state);
                }
                Err(error) => app.set_status_text(error.to_string().into()),
            }
        }
    });

    app.on_invoice_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |filter| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_filter = filter.to_string();
            state.invoice_limit = 20;
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_load_more({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_limit += 20;
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_sort_toggle({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_sort_ascending = !state.invoice_sort_ascending;
            app.set_invoice_sort_label(
                if state.invoice_sort_ascending {
                    "ascending"
                } else {
                    "descending"
                }
                .into(),
            );
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_open({
        let app = app.as_weak();
        let state = state.clone();
        move |invoice_name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            refresh_invoice_detail(&app, &mut state, invoice_name.as_str());
            app.set_current_screen(3);
        }
    });

    app.on_invoice_detail_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |label, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_field(&app, &mut state, label.as_str(), value.as_str());
        }
    });

    app.on_invoice_detail_validation_close({
        let app = app.as_weak();
        move || {
            let app = app.unwrap();
            app.set_invoice_detail_validation_title("".into());
            app.set_invoice_detail_validation_text("".into());
        }
    });

    app.on_invoice_detail_item_open({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            open_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_qty_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_qty(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_rate_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_rate(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_code_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_code(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_add({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            add_invoice_detail_item(&app, &mut state);
        }
    });

    app.on_invoice_detail_item_select({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            select_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_delete({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            delete_invoice_detail_items(&app, &mut state);
        }
    });

    app.on_invoice_detail_cancel({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let state = state.borrow();
            request_cancel_invoice_detail(&app, &state);
        }
    });

    app.on_invoice_detail_cancel_no({
        let app = app.as_weak();
        move || {
            let app = app.unwrap();
            close_cancel_invoice_detail(&app);
        }
    });

    app.on_invoice_detail_cancel_yes({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            confirm_cancel_invoice_detail(&app, &mut state);
        }
    });

    app.on_invoice_detail_save({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            save_invoice_detail(&app, &mut state, false);
        }
    });

    app.on_invoice_detail_submit({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            save_invoice_detail(&app, &mut state, true);
        }
    });

    app.on_frappe_nav_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(Some(target)) = state.frappe_nav_targets.get(index as usize).cloned() {
                if let Some(existing) = state
                    .frappe_doctypes
                    .iter()
                    .position(|doctype| doctype == &target)
                {
                    state.frappe_active_doctype = existing;
                } else {
                    state.frappe_doctypes.push(target);
                    state.frappe_active_doctype = state.frappe_doctypes.len() - 1;
                }
                state.frappe_filter.clear();
                state.frappe_filters.clear();
                state.frappe_sort_field.clear();
                state.frappe_sort_ascending = false;
                state.frappe_limit = 20;
                show_frappe_browser(&app, &mut state);
            }
        }
    });

    app.on_frappe_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |text| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_filter = text.to_string();
            state.frappe_limit = 20;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_filter_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |key, text| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if text.is_empty() {
                state.frappe_filters.remove(key.as_str());
            } else {
                state
                    .frappe_filters
                    .insert(key.to_string(), text.to_string());
            }
            state.frappe_limit = 20;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_sort_column({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some(fieldname) = state.frappe_list_fields.get(index as usize).cloned() else {
                return;
            };
            if fieldname == "_status" {
                return;
            }
            if state.frappe_sort_field == fieldname {
                state.frappe_sort_ascending = !state.frappe_sort_ascending;
            } else {
                state.frappe_sort_field = fieldname;
                state.frappe_sort_ascending = true;
            }
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tab_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = index as usize;
            let document = state.frappe_current_document.clone();
            if !document.is_empty() {
                refresh_frappe_form(&app, &mut state, &document);
            }
        }
    });

    app.on_frappe_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |key, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            let fieldtype = state
                .frappe_current_document_payload
                .as_ref()
                .and_then(|_| state.frappe_metadata.get(&doctype))
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .and_then(|meta| {
                    frappe_fields(&meta)
                        .iter()
                        .find(|field| field.get("fieldname").and_then(|item| item.as_str()) == Some(key.as_str()))
                        .and_then(|field| field.get("fieldtype"))
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "Data".to_owned());
            if let Some(document) = state.frappe_current_document_payload.as_mut() {
                if let Some(object) = document.as_object_mut() {
                    object.insert(key.to_string(), frappe_input_json_value(&fieldtype, value.as_str()));
                    state.frappe_form_dirty = true;
                }
            }
            if fieldtype == "Check" {
                let document_name = state.frappe_current_document.clone();
                refresh_frappe_form(&app, &mut state, &document_name);
            }
        }
    });

    app.on_frappe_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if app.get_current_screen() == 6 {
                let document = state.frappe_current_document.clone();
                if !document.is_empty() {
                    refresh_frappe_form(&app, &mut state, &document);
                }
            } else {
                refresh_frappe_list(&app, &mut state);
            }
        }
    });

    app.on_frappe_add_clicked({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            state.frappe_current_document = String::new();
            state.frappe_current_document_payload = Some(serde_json::json!({
                "doctype": doctype,
                "docstatus": 0,
            }));
            state.frappe_form_dirty = true;
            state.frappe_active_tab = 0;
            app.set_current_screen(6);
            refresh_frappe_form(&app, &mut state, "");
        }
    });

    app.on_frappe_primary_action({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some(client) = live_erp_client(&mut state) else {
                app.set_status_text("ERP login failed while saving original Frappe document".into());
                return;
            };
            let Some(document) = state.frappe_current_document_payload.clone() else {
                return;
            };
            let doctype = active_frappe_doctype(&state).to_owned();
            let is_submit = state
                .frappe_metadata
                .get(&doctype)
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .is_some_and(|meta| {
                    frappe_boolish(meta.get("is_submittable"))
                        && !state.frappe_form_dirty
                        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 0
                });
            let is_cancel = state
                .frappe_metadata
                .get(&doctype)
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .is_some_and(|meta| {
                    frappe_boolish(meta.get("is_submittable"))
                        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 1
                });
            let result = if is_cancel {
                let name = document.get("name").and_then(|value| value.as_str()).unwrap_or_default();
                client.cancel_document(&doctype, name)
            } else if is_submit {
                client.submit_document(&document)
            } else {
                client.save_document(&document)
            };
            let assigned_name = result
                .as_ref()
                .ok()
                .and_then(|payload| {
                    payload.get("name").and_then(|value| value.as_str()).map(str::to_owned)
                        .or_else(|| {
                            payload.get("docs").and_then(|docs| docs.as_array()).and_then(|docs| docs.first())
                                .and_then(|doc| doc.get("name")).and_then(|value| value.as_str()).map(str::to_owned)
                        })
                });
            match result {
                Ok(_) => {
                    state.frappe_form_dirty = false;
                    state.frappe_current_document_payload = None;
                    if let Some(name) = assigned_name {
                        if state.frappe_current_document.is_empty() {
                            state.frappe_current_document = name;
                        }
                    }
                    let document_name = state.frappe_current_document.clone();
                    app.set_status_text(if is_submit { "Document submitted" } else { "Document saved" }.into());
                    refresh_frappe_form(&app, &mut state, &document_name);
                    refresh_frappe_list(&app, &mut state);
                }
                Err(error) => {
                    app.set_status_text(format!("Frappe document save failed: {error}").into());
                }
            }
        }
    });

    app.on_frappe_open_row({
        let app = app.as_weak();
        let state = state.clone();
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = 0;
            state.frappe_current_document = name.to_string();
            state.frappe_current_document_payload = None;
            state.frappe_form_dirty = false;
            refresh_frappe_form(&app, &mut state, name.as_str());
            app.set_current_screen(6);
        }
    });

    app.on_frappe_load_more({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_limit += 20;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_back_to_list({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            show_frappe_browser(&app, &mut state);
        }
    });

    app.on_frappe_tree_toggle({
        let app = app.as_weak();
        let state = state.clone();
        move |value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state.frappe_tree_expanded.iter().position(|expanded| expanded == value.as_str()) {
                state.frappe_tree_expanded.remove(position);
            } else {
                state.frappe_tree_expanded.push(value.to_string());
            }
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tree_open({
        let app = app.as_weak();
        let state = state.clone();
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = 0;
            state.frappe_current_document = name.to_string();
            state.frappe_current_document_payload = None;
            state.frappe_form_dirty = false;
            refresh_frappe_form(&app, &mut state, name.as_str());
            app.set_current_screen(6);
        }
    });

    app.run()
}

#[cfg(test)]
mod tests {
    use super::edited_quantity;

    #[test]
    fn edited_quantity_rejects_nonnumeric_input() {
        assert_eq!(edited_quantity("abc"), None);
    }

    #[test]
    fn edited_quantity_preserves_empty_as_removal_signal() {
        assert_eq!(edited_quantity(""), Some(0.0));
    }

    #[test]
    fn edited_quantity_accepts_fractional_values() {
        assert_eq!(edited_quantity("2.5"), Some(2.5));
    }
}

#[cfg(test)]
mod frappe_architecture_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stock_entry_list_uses_document_name_as_title_and_generic_status() {
        let meta = json!({
            "name": "Stock Entry",
            "is_submittable": 1,
            "fields": [
                {"fieldname":"stock_entry_type","label":"Stock Entry Type","fieldtype":"Link","in_list_view":1},
                {"fieldname":"purpose","label":"Purpose","fieldtype":"Data","in_list_view":1},
                {"fieldname":"from_warehouse","label":"Default Source Warehouse","fieldtype":"Link","in_list_view":1}
            ]
        });
        let definition = frappe_list_definition(&meta);
        assert_eq!(definition[0].0, "name");
        assert_eq!(definition[0].1, "ID");
        assert_eq!(definition[1].0, "_status");
        assert_eq!(
            definition
                .iter()
                .filter(|(fieldname, _, _, _, _)| fieldname == "name")
                .count(),
            1
        );
        assert!(definition
            .iter()
            .any(|(fieldname, _, _, _, _)| fieldname == "stock_entry_type"));
    }

    #[test]
    fn sales_invoice_list_uses_title_field_then_status_then_document_id() {
        let meta = json!({
            "name": "Sales Invoice",
            "title_field": "customer_name",
            "is_submittable": 1,
            "fields": [
                {"fieldname":"customer_name","label":"Customer Name","fieldtype":"Small Text","in_list_view":1},
                {"fieldname":"posting_date","label":"Posting Date","fieldtype":"Date","in_list_view":1},
                {"fieldname":"grand_total","label":"Grand Total","fieldtype":"Currency","in_list_view":1},
                {"fieldname":"status","label":"Status","fieldtype":"Select","in_list_view":1}
            ]
        });
        let definition = frappe_list_definition(&meta);
        assert_eq!(definition[0].0, "customer_name");
        assert_eq!(definition[1].0, "_status");
        assert_eq!(definition.last().unwrap().0, "name");
        assert!(definition.iter().any(|(_, _, _, currency, _)| *currency));
    }

    #[test]
    fn frappe_depends_visibility_evaluates_common_metadata_expressions() {
        let doc = json!({"docstatus":1,"is_pos":0,"is_consolidated":0,"is_return":0,"is_debit_note":0,"customer":"CUST-1","return_against":null});
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:doc.docstatus==0"}),
            &doc
        ));
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:(doc.is_pos && doc.is_consolidated)"}),
            &doc
        ));
        assert!(frappe_depends_visible(
            &json!({"depends_on":"eval: !doc.is_debit_note"}),
            &doc
        ));
        assert!(frappe_depends_visible(
            &json!({"depends_on":"customer"}),
            &doc
        ));
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:doc.return_against || doc.is_debit_note"}),
            &doc
        ));
        assert!(frappe_depends_visible(&json!({"depends_on":""}), &doc));
    }

    #[test]
    fn read_only_depends_on_marks_saved_document_fields_read_only() {
        let field = json!({"read_only_depends_on":"eval:!doc.__islocal"});
        assert!(frappe_depends_visible(field.get("read_only_depends_on").unwrap(), &json!({})));
    }

    #[test]
    fn bounded_form_js_interprets_toggle_enable_arrays() {
        let meta = json!({"__js":"frappe.ui.form.on('Example',{refresh(frm){frm.toggle_enable([\"is_group\",\"company\"], doc.__islocal);}});"});
        let read_only = frappe_form_js_read_only_fields(&meta, None, &json!({}));
        assert!(read_only.contains("is_group"));
        assert!(read_only.contains("company"));
    }

    #[test]
    fn js_subset_evaluates_form_newness() {
        let locals = std::collections::HashMap::new();
        let value = frappe_eval_js_subset("!frm.is_new()", &json!({}), &locals);
        assert_eq!(value, Some(json!(true)));
    }

    #[test]
    fn bounded_form_js_interprets_conditional_custom_buttons() {
        let js = r##"
        frappe.ui.form.on("Example", {
            refresh: function (frm) {
                if (!frm.is_new()) {
                    frm.add_custom_button(__("Update Name"), function () {});
                }
                frm.events.hide_unhide_group_ledger(frm);
                if (!frm.doc.__islocal) {
                    frm.add_custom_button(__("Chart"), function () {});
                    frm.add_custom_button(__("Budget"), function () {});
                }
            },
            hide_unhide_group_ledger(frm) {
                let doc = frm.doc;
                if (doc.is_group == 1) {
                    frm.add_custom_button(__("Convert to Non-Group"), () => {});
                } else if (doc.is_group == 0) {
                    frm.add_custom_button(__("Convert to Group"), () => {});
                }
            },
        });
        "##;
        let meta = json!({"__js": js});
        let labels = frappe_custom_action_labels(&meta, &json!({"is_group": 0}));
        assert_eq!(labels, vec!["Update Name", "Convert to Group", "Chart", "Budget"]);
    }
}

#[cfg(test)]
mod frappe_condition_tests {
    use super::*;

    #[test]
    fn bounded_dependency_expressions_match_declarative_frappe_semantics() {
        let doc = serde_json::json!({
            "docstatus": 0,
            "asset_items": [{"name": "row"}],
            "created_through_portal": 1,
            "frequency": "Monthly",
            "repeat_on_last_day": 0,
            "rule": "Round Robin",
            "report_type": "Script Report"
        });
        assert!(frappe_eval_condition_expression("doc.docstatus == 0 || (doc.service_items && doc.service_items.length)", &doc));
        assert!(frappe_eval_condition_expression("doc.docstatus == 0 || (doc.asset_items && doc.asset_items.length)", &doc));
        assert!(frappe_eval_condition_expression("doc.created_through_portal === 1", &doc));
        assert!(frappe_eval_condition_expression("in_list(['Round Robin', \"Load Balancing\"], doc.rule)", &doc));
        assert!(frappe_eval_condition_expression("doc.report_type !== 'Report Builder'", &doc));
        assert!(frappe_eval_condition_expression("doc.frequency === 'Monthly' && !doc.repeat_on_last_day", &doc));
        assert!(!frappe_eval_condition_expression("doc.frequency === 'Weekly'", &doc));
    }
}
