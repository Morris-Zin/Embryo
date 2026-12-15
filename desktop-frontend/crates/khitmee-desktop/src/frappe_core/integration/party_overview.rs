use super::*;
use super::party_groups::open_credit_prompt;
use crate::frappe_report::format::value_as_f64;
use khitmee_erp::report::{ReportChart, ReportChartDataset};
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

const PERIODS: &[&str] = &["Current Fiscal Year", "Last 12 Months", "This Quarter", "Last Fiscal Year"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dataset {
    Position,
    Balances,
    Recent,
}

struct PartyOverview {
    doctype: &'static str,
    prefix: &'static str,
    key: &'static str,
    invoice: &'static str,
    net: &'static str,
    net_label: &'static str,
    balance: &'static str,
    balance_label: &'static str,
    advances_label: &'static str,
    ledger: &'static str,
    analytics: &'static str,
}

impl PartyOverview {
    fn overview_error(&self) -> &'static str {
        if self.key == "customer" { "Could not load sales" } else { "Could not load purchases" }
    }

    fn transaction_types(&self) -> &'static [&'static str] {
        if self.doctype == "Customer" {
            &["All Document Types", "Sales Invoice", "Sales Order", "Payment Entry"]
        } else {
            &["All Document Types", "Purchase Invoice", "Purchase Order", "Purchase Receipt", "Payment Entry"]
        }
    }

    fn pref_path(&self, client: &ErpClient, field: &str) -> Option<PathBuf> {
        let root = if let Some(dir) = env::var_os("KHITMEE_STATE_DIR") {
            PathBuf::from(dir)
        } else {
            if cfg!(test) || env::var_os("SLINT_MCP_PORT").is_some()
                || env::var_os("KHITMEE_ALLOW_MULTIPLE_INSTANCES").is_some() { return None; }
            crate::app_state::default_state_path().parent()?.to_owned()
        };
        let mut hash = DefaultHasher::new();
        reqwest::Url::parse(client.base_url()).ok()?.origin().ascii_serialization().hash(&mut hash);
        Some(root.join("party-overview").join(format!("{:016x}", hash.finish()))
            .join(format!("{}-overview-{field}.json", self.key)))
    }

    fn fetch(&self, client: &ErpClient, name: &str, overview: &Overview, dataset: Dataset) -> Result<Value, ()> {
        let mut args = json!({(self.key): name, "company": overview.company});
        let method = match dataset {
            Dataset::Position => {
                args["period"] = json!(overview.period);
                format!("get_{}_overview", self.key)
            }
            Dataset::Balances => self.balance.into(),
            Dataset::Recent => {
                args["doc_type"] = json!(overview.doc_type);
                args["limit"] = json!(10);
                format!("get_{}_transactions", self.key)
            }
        };
        client.post_method(&format!("{}.{method}", self.prefix), &args).map_err(|_| ())
    }

    fn for_doctype(doctype: &str) -> Option<Self> {
        match doctype {
            "Customer" => Some(Self {
                doctype: "Customer", prefix: "erpnext.selling.doctype.customer.customer_overview",
                key: "customer", invoice: "Sales Invoice", net: "net_sales", net_label: "Net Sales",
                balance: "get_customer_receivables", balance_label: "Receivable", advances_label: "Advances",
                ledger: "Accounts Receivable", analytics: "Sales Analytics",
            }),
            "Supplier" => Some(Self {
                doctype: "Supplier", prefix: "erpnext.buying.doctype.supplier.supplier_overview",
                key: "supplier", invoice: "Purchase Invoice", net: "net_purchases", net_label: "Net Purchases",
                balance: "get_supplier_payables", balance_label: "Payable", advances_label: "Advances Paid",
                ledger: "Accounts Payable", analytics: "Purchase Analytics",
            }),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::frappe_core) struct Overview {
    pub company: String,
    period: String,
    doc_type: String,
    accounts: bool,
    sales: Value,
    balances: Value,
    recent: Value,
    loading: [bool; 3],
    errors: [bool; 3],
}

// erpnext/public/js/utils.js set_party_dashboard_indicators; customer.js adds loyalty rows itself.
pub(in crate::frappe_core) fn dashboard_indicators(doctype: &str, document: &Value, base_x: f32, y: f32, width: f32) -> (Vec<FrappeDashboardIndicator>, f32) {
    let Some(companies) = document["__onload"]["dashboard_info"].as_array() else { return (Vec::new(), 0.0) };
    if companies.is_empty() { return (Vec::new(), 0.0) }
    let points = |info: &Value| info["loyalty_points"].as_i64().map(|points| points.to_string())
        .or_else(|| info["loyalty_points"].as_f64().map(|points| points.to_string()))
        .unwrap_or_else(|| info["loyalty_points"].as_str().unwrap_or_default().to_owned());
    if doctype == "Customer" {
        let loyalty: Vec<_> = companies.iter().filter(|info| value_as_f64(&info["loyalty_points"]).is_some_and(|points| points != 0.0)).collect();
        let rows: Vec<_> = loyalty.iter().map(|info| {
            let company = info["company"].as_str().unwrap_or_default();
            let text = if loyalty.len() > 1 { format!("Loyalty Points ({company}): {}", points(info)) }
                else { format!("Loyalty Points: {}", points(info)) };
            (text, "blue")
        }).collect();
        return indicator_rows(&rows, base_x, y, width);
    }
    let defaults = crate::format::site_sysdefaults();
    let labels = |info: &Value| {
        let currency = info["currency"].as_str();
        let billing = crate::format::format_currency(value_as_f64(&info["billing_this_year"]).unwrap_or_default(), currency, &defaults);
        let balance_label = info["balance_label"].as_str().filter(|label| !label.is_empty()).unwrap_or("Total Unpaid");
        let balance_amount = value_as_f64(&info["balance_amount"]).unwrap_or_default();
        let balance = crate::format::format_currency(balance_amount, currency, &defaults);
        let balance_color = if balance_label != "Total Unpaid" || balance_amount == 0.0 { "green" } else { "orange" };
        let mut rows = vec![
            (format!("Annual Billing: {billing}"), "blue"),
            (format!("{balance_label}: {balance}"), balance_color),
        ];
        if value_as_f64(&info["loyalty_points"]).is_some_and(|points| points != 0.0) {
            rows.push((format!("Loyalty Points: {}", points(info)), "blue"));
        }
        rows
    };
    let mut items = Vec::new();
    if companies.len() == 1 {
        return indicator_rows(&labels(&companies[0]), base_x, y, width);
    }
    let column_width = width / 2.0;
    let mut row_offsets = Vec::new();
    let mut offset = 0.0;
    for pair in companies.chunks(2) {
        row_offsets.push(offset);
        offset += pair.iter().map(|info| 30.0 + labels(info).len() as f32 * 29.0).fold(0.0, f32::max);
    }
    for (index, info) in companies.iter().enumerate() {
        let row = index / 2;
        let x = base_x + (index % 2) as f32 * column_width + 15.0;
        let item_width = column_width - 30.0;
        let top = y + row_offsets[row];
        let company = info["company"].as_str().unwrap_or_default();
        items.push(FrappeDashboardIndicator {
            text: company.into(), color: "".into(), company: company.into(), heading: true,
            x, y: top + 8.0, width: item_width, height: 20.0,
        });
        for (line, (text, color)) in labels(info).iter().enumerate() {
            items.push(FrappeDashboardIndicator {
                text: text.as_str().into(), color: (*color).into(), company: company.into(), heading: false,
                x, y: top + 32.0 + line as f32 * 29.0, width: item_width, height: 21.0,
            });
        }
    }
    (items, offset)
}

fn indicator_rows(rows: &[(String, &str)], base_x: f32, y: f32, width: f32) -> (Vec<FrappeDashboardIndicator>, f32) {
    let columns = rows.len().min(4).max(1) as f32;
    let column_width = width / columns;
    let items = rows.iter().enumerate().map(|(index, (text, color))| FrappeDashboardIndicator {
        text: text.as_str().into(), color: (*color).into(), company: "".into(), heading: false,
        x: base_x + (index as f32 % columns) * column_width + 15.0,
        y: y + (index as f32 / columns).floor() * 30.0,
        width: column_width - 30.0, height: 22.0,
    }).collect();
    (items, (rows.len() as f32 / columns).ceil() * 30.0)
}

#[cfg(test)]
fn load(
    client: &ErpClient, doctype: &str, name: &str, boot: Option<&Value>, current: Option<&Overview>,
) -> (Option<Value>, Option<Overview>) {
    let Some(party) = PartyOverview::for_doctype(doctype) else { return (None, None) };
    let companies = party.companies(client, name);
    let overview = party.prepare(client, &companies, boot, current).map(|mut overview| {
        for &dataset in overview.datasets() {
            overview.finish(dataset, party.fetch(client, name, &overview, dataset));
        }
        overview
    });
    (Some(companies), overview)
}

pub(in crate::frappe_core) fn show(app: &AppWindow, state: &mut PilotState) {
    let Some(party) = PartyOverview::for_doctype(active_frappe_doctype(state)) else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let name = state.frappe_current_document.clone();
    let form = state.desk_loads.form.current();
    let Some(extras) = state.desk_loads.form_extras.as_mut() else { return };
    if name.is_empty() || extras.customer_companies.is_some() || extras.party_overview_request == Some(form)
        || !app.get_frappe_form_panels().iter().any(|panel| matches!(panel.kind.as_str(), "overview" | "party-overview"))
    {
        return;
    }
    extras.party_overview_request = Some(form);
    let previous = extras.party_overview.clone();
    let boot = state.frappe_boot.clone();
    spawn_desk_background(app, &state.desk_loads.party_overview_open, move || {
        let companies = party.companies(&client, &name);
        let overview = party.prepare(&client, &companies, boot.as_ref(), previous.as_ref());
        (party, companies, overview)
    }, move |app, state, _, (party, companies, overview)| {
        if !state.desk_loads.form.is_current(form) { return; }
        let Some(extras) = state.desk_loads.form_extras.as_mut() else { return };
        extras.customer_companies = Some(companies);
        extras.party_overview = overview;
        let datasets = extras.party_overview.as_ref().map_or(&[][..], Overview::datasets);
        fetch_datasets(app, state, &party, datasets);
    });
}

impl PartyOverview {
    fn companies(&self, client: &ErpClient, name: &str) -> Value {
        client.post_method(&format!("{}.get_{}_companies", self.prefix, self.key), &json!({(self.key): name}))
            .unwrap_or_default()
    }

    fn prepare(&self, client: &ErpClient, companies: &Value, boot: Option<&Value>, current: Option<&Overview>) -> Option<Overview> {
        let pref = |field| -> Option<String> {
            serde_json::from_slice(&std::fs::read(self.pref_path(client, field)?).ok()?).ok()
        };
        let preferred_company = current.map(|current| current.company.clone()).or_else(|| pref("company"));
        let company = companies.as_array().and_then(|companies| {
            let default = boot.and_then(|boot| boot["user"]["defaults"].get("Company").or_else(|| boot["user"]["defaults"].get("company")));
            let default = default.and_then(|value| value.as_array().and_then(|items| items.first()).or(Some(value)))
                .and_then(Value::as_str);
            preferred_company.as_deref().filter(|company| !company.is_empty()).or(default)
                .filter(|default| companies.iter().any(|company| company == *default))
                .or_else(|| companies.first().and_then(Value::as_str))
        })?;
        let accounts = [self.invoice, "GL Entry"].iter()
            .all(|doctype| frappe_boot_user_can(boot, "can_read", doctype));
        let period = current.map(|current| current.period.clone()).or_else(|| pref("period"))
            .filter(|value| PERIODS.contains(&value.as_str())).unwrap_or_else(|| PERIODS[0].into());
        let doc_type = current.map_or_else(|| "All".into(), |current| current.doc_type.clone());
        Some(Overview { company: company.into(), period, doc_type,
            accounts, sales: Value::Null, balances: Value::Null, recent: Value::Null, loading: [false; 3], errors: [false; 3] })
    }
}

fn status_theme(status: &str) -> &'static str {
    match status {
        "Paid" | "Completed" => "green",
        "Submitted" | "To Bill" => "blue",
        "Unpaid" | "Partly Paid" | "Partly Billed" | "To Deliver" | "To Deliver and Bill"
        | "To Receive" | "To Receive and Bill" | "To Pay" => "orange",
        "Overdue" => "red",
        _ => "gray",
    }
}

fn period_range(range: &Value) -> String {
    let date = |field: &str| chrono::NaiveDate::parse_from_str(range[field].as_str()?, "%Y-%m-%d").ok();
    let (Some(from), Some(to)) = (date("from_date"), date("to_date")) else { return String::new() };
    use chrono::Datelike;
    let from_format = if from.year() == to.year() { "%-d %b" } else { "%-d %b %Y" };
    format!("{} – {}", from.format(from_format), to.format("%-d %b %Y"))
}

fn overview_card(label: &str, value: impl Into<SharedString>, caption: impl Into<SharedString>, target: &str) -> PartyOverviewCard {
    PartyOverviewCard { label: label.into(), value: value.into(), caption: caption.into(), target: target.into(), loading: false }
}

fn loading_card(label: &str) -> PartyOverviewCard {
    PartyOverviewCard { label: label.into(), loading: true, ..Default::default() }
}

fn counted(count: f64, singular: &str) -> String {
    format!("{count} {singular}{}", if count == 1.0 { "" } else { "s" })
}

fn delta(card: &Value, suffix: &str) -> Option<String> {
    let value = value_as_f64(&card["delta"])?;
    let magnitude = (value.abs() * 10.0).round() / 10.0;
    let sign = if value < 0.0 { "−" } else if value > 0.0 { "+" } else { "" };
    let text = if value != 0.0 && magnitude == 0.0 { "<0.1".into() } else { magnitude.to_string() };
    Some(format!("{sign}{text}% {suffix}"))
}

pub(in crate::frappe_core) fn empty_actions<'a>(doctype: &str, boot: Option<&'a Value>) -> impl Iterator<Item = &'static str> + 'a {
    let targets = if doctype == "Customer" { ["Quotation", "Sales Order"] } else { ["Request for Quotation", "Purchase Order"] };
    targets.into_iter().filter(move |target| frappe_boot_user_can(boot, "can_create", target))
}

fn n(value: &Value) -> f64 {
    value_as_f64(value).unwrap_or_default()
}

fn donut(slices: &[(&str, f64, i32)], positive_only: bool) -> (Option<ReportChart>, Vec<i32>) {
    let (rows, colors): (Vec<_>, Vec<_>) = slices.iter().filter(|slice| !positive_only || slice.1 > 0.0)
        .map(|(label, value, color)| (json!({"label": label, "value": value}), *color)).unzip();
    (plot("donut", &json!(rows), "label", &[("", "value")]), colors)
}

fn plot(kind: &str, rows: &Value, x: &str, series: &[(&str, &str)]) -> Option<ReportChart> {
    let rows = rows.as_array()?;
    let labels = rows.iter().map(|row| {
        let label = row[x].as_str().unwrap_or_default();
        chrono::NaiveDate::parse_from_str(label, "%Y-%m-%d").ok()
            .filter(|_| x == "month").map_or_else(|| label.into(), |date| date.format("%b %Y").to_string())
    }).collect();
    let datasets: Vec<_> = series.iter().map(|(name, field)| ReportChartDataset {
        name: (*name).into(),
        values: rows.iter().map(|row| crate::frappe_report::format::value_as_f64(&row[*field]).unwrap_or_default()).collect(),
    }).collect();
    if !datasets.iter().any(|series| series.values.iter().any(|value| *value != 0.0)) { return None; }
    Some(ReportChart { title: String::new(), chart_type: kind.into(), labels, datasets, colors: Vec::new(), options: Default::default() })
}

pub(super) fn change(app: &AppWindow, state: &mut PilotState, field: &str, value: &str) {
    let Some(party) = PartyOverview::for_doctype(active_frappe_doctype(state)) else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let Some(extras) = state.desk_loads.form_extras.as_mut() else { return };
    let Some(overview) = extras.party_overview.as_mut() else { return };
    let datasets: &[Dataset] = match field {
        "company" if overview.company != value && extras.customer_companies.as_ref().and_then(Value::as_array)
            .is_some_and(|rows| rows.iter().any(|company| company == value)) => {
                overview.company = value.into();
                if overview.accounts { &[Dataset::Position, Dataset::Balances, Dataset::Recent] }
                else { &[Dataset::Position, Dataset::Recent] }
            }
        "period" if overview.accounts && overview.period != value && PERIODS.contains(&value) => {
            overview.period = value.into();
            &[Dataset::Position]
        }
        "doc_type" if party.transaction_types().contains(&value) => {
            let value = if value == "All Document Types" { "All" } else { value };
            if overview.doc_type == value { return; }
            overview.doc_type = value.into();
            &[Dataset::Recent]
        }
        _ => return,
    };
    if field != "doc_type" {
        if let Some(path) = party.pref_path(&client, field) {
            super::super::route_cache::write_cache(path, &value);
        }
    }
    fetch_datasets(app, state, &party, datasets);
}

fn fetch_datasets(app: &AppWindow, state: &mut PilotState, party: &PartyOverview, datasets: &[Dataset]) {
    let Some(client) = state.erp_client.clone() else { return };
    let form = state.desk_loads.form.current();
    if let Some(overview) = state.desk_loads.form_extras.as_mut().and_then(|extras| extras.party_overview.as_mut()) {
        for &dataset in datasets {
            if dataset != Dataset::Position {
                *overview.data_mut(dataset) = Value::Null;
            }
            overview.loading[dataset as usize] = true;
            let (client, overview, name) = (client.clone(), overview.clone(), state.frappe_current_document.clone());
            let doctype = party.doctype;
            spawn_desk_background(app, &state.desk_loads.party_overview[dataset as usize], move || {
                PartyOverview::for_doctype(doctype).unwrap().fetch(&client, &name, &overview, dataset)
            }, move |app, state, _, data| {
                if !state.desk_loads.form.is_current(form) { return; }
                if let Some(overview) = state.desk_loads.form_extras.as_mut().and_then(|extras| extras.party_overview.as_mut()) {
                    overview.finish(dataset, data);
                    repaint_frappe_form(app, state);
                }
            });
        }
    }
    repaint_frappe_form(app, state);
}

impl Overview {
    fn datasets(&self) -> &'static [Dataset] {
        if self.accounts { &[Dataset::Position, Dataset::Balances, Dataset::Recent] }
        else { &[Dataset::Position, Dataset::Recent] }
    }

    fn pipeline(&self, party: &PartyOverview, name: &str, boot: Option<&Value>) -> Vec<(PartyOverviewCard, &'static str, Value)> {
        let company = &self.company;
        let pipeline = &self.sales["pipeline"];
        let loading = self.loading[Dataset::Position as usize];
        let n = |key: &str, field: &str| value_as_f64(&pipeline[key][field]).unwrap_or_default();
        let orders = |key: &str| json!({"company": company, "name": ["in", pipeline[key]["orders"].as_array().cloned().unwrap_or_default()]});
        let extra = |key: &str, field: &str, suffix: &str| {
            let count = n(key, field);
            if count != 0.0 { format!(" · {count} {suffix}") } else { String::new() }
        };
        let due = pipeline["receipt"]["next_due"].as_str()
            .and_then(|date| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
            .map_or_else(String::new, |date| format!(" · next due {}", date.format("%-d %b")));
        let late = n("late", "days_late");
        let mut cards = Vec::new();
        let mut add = |key: &str, label: &str, doctype: &'static str, singular: &str, empty: &str, extra: String, options: Value| {
            if !frappe_boot_user_can(boot, "can_read", doctype) { return; }
            let data: &Value = &pipeline[key];
            if loading {
                cards.push((loading_card(label), doctype, options));
            } else if !data.is_null() {
                let count = n(key, "count");
                let caption = if count == 0.0 { empty.into() } else { counted(count, singular) + &extra };
                cards.push((overview_card(label, self.money0(&data["value"], boot), caption, key), doctype, options));
            }
        };
        if party.key == "customer" {
            let mut orders = json!({"customer": name, "company": company, "docstatus": 1, "status": ["not in", ["Closed", "Completed", "On Hold"]]});
            let mut delivery = orders.clone();
            delivery["per_delivered"] = json!(["<", 100]);
            delivery["skip_delivery_note"] = json!(0);
            orders["per_billed"] = json!(["<", 100]);
            add("quotations", "Open Quotations", "Quotation", "quotation", "None open", String::new(),
                json!({"quotation_to": "Customer", "party_name": name, "company": company, "status": "Open"}));
            add("delivery", "Pending Delivery", "Sales Order", "order", "Nothing to deliver", extra("delivery", "past_due", "past promised date"), delivery);
            add("billing", "Pending Billing", "Sales Order", "order", "Nothing to bill", " · not fully billed".into(), orders);
            if self.accounts {
                add("invoices", "Unpaid Invoices", "Sales Invoice", "invoice", "Nothing unpaid", extra("invoices", "overdue", "overdue"),
                    json!({"customer": name, "company": company, "docstatus": 1, "is_return": 0, "outstanding_amount": [">", 0]}));
            }
        } else {
            add("quotations", "Open Supplier Quotations", "Supplier Quotation", "quotation", "None open", extra("quotations", "expiring", "expiring this week"),
                json!({"supplier": name, "company": company, "docstatus": 1, "status": ["in", ["Submitted", "Partially Ordered"]]}));
            add("receipt", "Pending Receipt", "Purchase Order", "order", "Nothing to receive", due, orders("receipt"));
            add("billing", "Pending Billing", "Purchase Order", "order", "Nothing to bill", " · received, not billed".into(), orders("billing"));
            let late = if late == 0.0 { String::new() } else { format!(" · oldest {} late", counted(late, "day")) };
            add("late", "Overdue Deliveries", "Purchase Order", "order", "Nothing overdue", late, orders("late"));
        }
        cards
    }

    fn pipeline_note(&self, party: &PartyOverview) -> &'static str {
        let count = |key: &str| frappe_truthy(self.sales["pipeline"][key].get("count"));
        match party.key {
            "customer" if count("delivery") && count("billing") => "The same order can appear under both Pending Delivery and Pending Billing.",
            "supplier" if count("receipt") && (count("billing") || count("late")) => "The same order can appear under Pending Receipt, Pending Billing and Overdue Deliveries.",
            _ => "",
        }
    }

    fn finish(&mut self, dataset: Dataset, result: Result<Value, ()>) {
        self.loading[dataset as usize] = false;
        self.errors[dataset as usize] = result.is_err();
        *self.data_mut(dataset) = result.unwrap_or_default();
    }

    fn data_mut(&mut self, dataset: Dataset) -> &mut Value {
        match dataset {
            Dataset::Position => &mut self.sales,
            Dataset::Balances => &mut self.balances,
            Dataset::Recent => &mut self.recent,
        }
    }

    pub(in crate::frappe_core) fn project(&self, doctype: &str, name: &str, companies: Option<&Value>, boot: Option<&Value>, can_write: bool) -> PartyOverviewDetails {
        let Some(party) = PartyOverview::for_doctype(doctype) else { return Default::default() };
        let model = |values: &[&str]| slint_model(values.iter().map(|value| (*value).into()).collect());
        let currency = self.sales["currency"].as_str().or_else(|| self.balances["currency"].as_str());
        let defaults = crate::format::site_sysdefaults();
        let money = |value: &Value| crate::frappe_report::format::value_as_f64(value)
            .map(|value| crate::format::format_currency(value, currency, &defaults)).unwrap_or_default().into();
        let rows = self.recent.as_array().into_iter().flatten().filter_map(|row| Some(PartyRecentTransaction {
            name: row["name"].as_str()?.into(), doctype: row["doctype"].as_str()?.into(),
            type_label: row["type_label"].as_str().unwrap_or_default().into(),
            date: crate::format::format_date(row["date"].as_str().unwrap_or_default(), &defaults).into(),
            status: row["status"].as_str().unwrap_or_default().into(),
            status_theme: status_theme(row["status"].as_str().unwrap_or_default()).into(), amount: money(&row["amount"]),
            outstanding: if crate::frappe_report::format::value_as_f64(&row["outstanding"]).is_some_and(|value| value > 0.0) {
                money(&row["outstanding"])
            } else { "—".into() },
        })).collect();
        let pipeline = self.pipeline(&party, name, boot);
        PartyOverviewDetails {
            companies: slint_model(companies.and_then(Value::as_array).into_iter().flatten()
                .filter_map(Value::as_str).map(Into::into).collect()),
            company: self.company.as_str().into(), period: self.period.as_str().into(),
            show_company: boot.and_then(|boot| boot["docs"].as_array())
                .into_iter().flatten().filter(|doc| doc["doctype"] == ":Company").count() != 1,
            periods: if self.accounts { model(PERIODS) } else { Default::default() },
            period_label: if doctype == "Customer" { "Sales Period" } else { "Purchase Period" }.into(),
            period_range: if self.loading[Dataset::Position as usize] { "".into() }
                else { period_range(&self.sales["period_range"]).into() },
            doc_types: model(party.transaction_types()),
            doc_type: if self.doc_type == "All" { "All Document Types" } else { &self.doc_type }.into(),
            outstanding_label: party.balance_label.into(), recent: slint_model(rows),
            recent_status: if self.loading[Dataset::Recent as usize] { "Loading recent transactions…" }
                else if self.errors[Dataset::Recent as usize] { "Could not load recent transactions" }
                else { "No transactions yet" }.into(),
            position: slint_model(self.cards(doctype, boot)),
            pipeline_status: if pipeline.is_empty() && !self.loading[Dataset::Position as usize] { party.overview_error() } else { "" }.into(),
            pipeline_note: self.pipeline_note(&party).into(),
            pipeline: slint_model(pipeline.into_iter().map(|(card, _, _)| card).collect()),
            charts: slint_model(self.charts(&party, boot, can_write)),
        }
    }

    fn charts(&self, party: &PartyOverview, boot: Option<&Value>, can_write: bool) -> Vec<PartyOverviewChart> {
        let customer = party.key == "customer";
        let mut charts = Vec::new();
        let mut add = |mut panel: PartyOverviewChart, dataset, section: &str, chart: Option<ReportChart>,
                       colors: &[i32], currency: bool| {
            let index = dataset as usize;
            let (data, error) = match dataset {
                Dataset::Position => (&self.sales, party.overview_error()),
                _ => (&self.balances, if customer { "Could not load receivables" } else { "Could not load payables" }),
            };
            panel.loading = self.loading[index];
            if panel.loading && section != "trend" {
                panel.status = "Loading…".into();
                panel.body_height = match section {
                    "credit" | "delivery" => 280.0,
                    "" => 180.0,
                    _ => panel.body_height,
                };
                panel.note = "".into();
                panel.error = false;
                if section == "credit" {
                    panel.action = "".into();
                    panel.subtitle = "".into();
                }
                if section == "delivery" {
                    panel.action = "".into();
                    panel.subtitle = "Order lines received by their due date".into();
                }
            } else if !panel.loading && (self.errors[index] || frappe_truthy(data["errors"].get(section))) {
                panel.status = error.into();
                panel.note = "".into();
                panel.error = true;
            } else if data.is_null() {
                panel.status = if panel.loading { "Loading…" } else { "Not available" }.into();
            } else if let Some(chart) = chart {
                let value = |n| if currency { self.money0(&json!(n), boot) } else { format!("{n:.0}") };
                let axis = |n| self.axis_money(n, boot);
                panel.plot = crate::frappe_report::chart::project_formatted(&chart, axis, value, value);
                panel.plot.categorical = slint_model(colors.to_vec());
                if !panel.center.is_empty() {
                    let total = chart.datasets.iter().flat_map(|set| &set.values).sum();
                    panel.plot.center = format!("{}\n{}", value(total), panel.center).into();
                }
            } else if panel.loading {
                panel.status = "Loading…".into();
                panel.body_height = 220.0;
            } else if panel.status.is_empty() {
                return;
            }
            charts.push(panel);
        };
        let trend = &self.sales["trend"];
        if self.accounts {
            let mut notes = Vec::new();
            if customer && n(&trend["average"]) != 0.0 {
                notes.push(format!("Avg {}", self.money0(&trend["average"], boot)));
            }
            if customer && frappe_truthy(trend.get("has_mtd")) {
                if let Some(month) = trend["points"].as_array().and_then(|points| points.last())
                    .and_then(|point| point["month"].as_str())
                    .and_then(|month| chrono::NaiveDate::parse_from_str(month, "%Y-%m-%d").ok())
                {
                    notes.push(format!("{} is month to date", month.format("%b")));
                }
            }
            let purchased = n(&trend["purchased"]);
            if !customer && purchased > 0.0 {
                let paid = n(&trend["paid"]);
                notes.push(format!("Paid {} of {} invoiced · {:.0}%", self.short_money(paid, boot),
                    self.short_money(purchased, boot), (paid / purchased * 100.0 + 0.5).floor()));
            }
            let chart = if customer { plot("area", &trend["points"], "month", &[("Net Sales", "value")]) }
                else { plot("bar", &trend["points"], "month", &[("Purchased", "purchased"), ("Paid", "paid")]) };
            add(PartyOverviewChart {
                title: (if customer { "Monthly Sales Trend" } else { "Purchases vs Payments" }).into(),
                subtitle: (if customer { "Monthly, net of returns" } else { "Invoiced and paid each month" }).into(),
                target: party.analytics.into(), action: party.analytics.into(), note: notes.join(" · ").into(),
                body_height: if customer { 220.0 } else { 280.0 }, ..Default::default()
            }, Dataset::Position, "trend", chart, &[1, 2], true);
        }
        if self.accounts && (!self.balances.is_null() || self.loading[1] || self.errors[1]) {
            let ageing = &self.balances["ageing"];
            let invoice = if customer { "invoices" } else { "bills" };
            let note = if n(&ageing["overdue"]) > 0.0 {
                let percent = (n(&ageing["overdue_pct"]) * 10.0).round() / 10.0;
                format!("Overdue {} · {percent}% of unpaid {invoice}", self.money0(&ageing["overdue"], boot))
            } else { "Nothing overdue".into() };
            add(PartyOverviewChart {
                title: (if customer { "Receivables Ageing" } else { "Payables Ageing" }).into(),
                subtitle: format!("Unpaid {invoice} by due date").into(), note: note.into(),
                target: party.ledger.into(), action: party.ledger.into(), body_height: 240.0, ..Default::default()
            }, Dataset::Balances, "", (n(&ageing["total"]) > 0.0).then(|| {
                plot("horizontal-bar", &ageing["buckets"], "label", &[("Outstanding", "value")])
            }).flatten(), &[1], true);
            if customer {
                let (panel, chart, colors) = self.credit_chart(boot, can_write);
                add(panel, Dataset::Balances, "credit", chart, &colors, true);
            }
        }
        let delivery = &self.sales["delivery"];
        if !customer && (self.loading[0] || self.sales.get("delivery") != Some(&Value::Null))
        {
            let lines = n(&delivery["lines"]);
            let scorecard = frappe_truthy(delivery.get("scorecard"));
            let (chart, colors) = donut(&[("On time", n(&delivery["on_time"]), 3),
                ("Received late", n(&delivery["late"]), 2), ("Overdue", n(&delivery["overdue"]), 1)], false);
            add(PartyOverviewChart {
                title: "Delivery Performance".into(),
                subtitle: if lines > 0.0 { format!("Across {} purchase {}", n(&delivery["orders"]),
                    if n(&delivery["orders"]) == 1.0 { "order" } else { "orders" }).into() }
                    else { "Order lines received by their due date".into() },
                action: (if scorecard { "Scorecard" } else { "" }).into(), target: "Supplier Scorecard".into(),
                body_height: 320.0, center: (if lines == 1.0 { "delivery" } else { "deliveries" }).into(),
                ..Default::default()
            }, Dataset::Position, "delivery", chart.filter(|_| lines > 0.0), &colors, false);
        }
        charts
    }

    fn credit_chart(&self, boot: Option<&Value>, can_write: bool) -> (PartyOverviewChart, Option<ReportChart>, Vec<i32>) {
        let credit = &self.balances["credit"];
        let limit = n(&credit["limit"]);
        let used = n(&credit["used"]).max(0.0);
        let mut panel = PartyOverviewChart { title: "Credit Limit".into(), target: "Credit Limit".into(),
            body_height: 180.0, ..Default::default() };
        if can_write && limit != 0.0 { panel.action = "Edit credit limit".into(); }
        if credit["used"].is_null() {
            panel.status = "Credit usage is unavailable with your permissions.".into();
        } else if limit == 0.0 {
            panel.status = "No credit limit".into();
            panel.note = format!("Set one for {} to check new orders and invoices against it.", self.company).into();
            if can_write { panel.action = "Set Credit Limit".into(); }
        } else {
            panel.subtitle = format!("{} of {} used", self.short_money(used, boot), self.short_money(limit, boot)).into();
            panel.body_height = 320.0;
            panel.center = "credit limit".into();
            if used > limit {
                panel.center = "used".into();
                panel.note = format!("Over credit limit by {}", self.money0(&json!(used - limit), boot)).into();
                panel.error = true;
            }
            let receivable = n(&self.balances["outstanding"]["value"]).clamp(0.0, used);
            let overdue = n(&self.balances["overdue"]["value"]).clamp(0.0, receivable);
            let (chart, colors) = donut(&[("Overdue", overdue, 1), ("Not due", receivable - overdue, 2),
                ("Unbilled orders", used - receivable, 4), ("Available", limit - used, 3)], true);
            return (panel, chart, colors);
        }
        (panel, None, Vec::new())
    }

}

fn compact_number(value: f64, country: &str, min_digits: usize, precision: usize) -> String {
    let raw = value.to_string();
    if raw.bytes().filter(u8::is_ascii_digit).count() < min_digits { return raw; }
    let rounded = (value.abs() + 0.5).floor();
    if rounded.to_string().len() < min_digits { return (value + 0.5).floor().to_string(); }
    let units: &[(f64, &str)] = match country {
        "Bangladesh" | "India" | "Myanmar" | "Pakistan" => &[(1e7, "Cr"), (1e5, "L"), (1e3, "K")],
        "Nepal" => &[(1e11, "Kh"), (1e9, "Ar"), (1e7, "Cr"), (1e5, "L"), (1e3, "K")],
        _ => &[(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "K")],
    };
    let (divisor, unit) = units.iter().copied().find(|(divisor, _)| rounded >= *divisor).unwrap_or((1.0, ""));
    let scaled = value / divisor;
    let mut label = scaled.to_string();
    if label.split_once('.').is_some_and(|(_, decimals)| decimals.len() > precision) {
        let factor = 10_f64.powi(precision as i32);
        let rounded = (scaled * factor).round() / factor;
        label = format!("{rounded:.precision$}");
    }
    if unit.is_empty() { label } else { format!("{label} {unit}") }
}

impl Overview {
    fn currency(&self) -> Option<&str> {
        self.sales["currency"].as_str().or_else(|| self.balances["currency"].as_str())
    }

    fn money0(&self, value: &Value, boot: Option<&Value>) -> String {
        self.money(n(value).round(), 0, boot)
    }

    fn money(&self, value: f64, precision: usize, boot: Option<&Value>) -> String {
        let (format, symbol, right) = self.currency_format(boot);
        let amount = khitmee_erp::sysdefaults::format_number_with_format(value, precision, &format);
        if symbol.is_empty() { amount }
        else if right { format!("{amount} {symbol}") }
        else { format!("{symbol} {amount}") }
    }

    fn short_money(&self, value: f64, boot: Option<&Value>) -> String {
        let (format, symbol, _) = self.currency_format(boot);
        let short = compact_number(value.abs(), if format.contains(",##,") { "India" } else { "" }, 4, 1);
        format!("{}{symbol}{short}", if value < 0.0 { "-" } else { "" })
    }

    fn axis_money(&self, value: f64, boot: Option<&Value>) -> String {
        let country = boot.and_then(|boot| boot["sysdefaults"]["country"].as_str()).unwrap_or_default();
        let short = compact_number(value, country, 3, 2);
        let (digits, unit) = short.split_once(' ').unwrap_or((&short, ""));
        let number = digits.parse::<f64>().unwrap_or_default();
        let precision = number.to_string().split_once('.').map_or(0, |(_, decimals)| decimals.len());
        let amount = self.money(number, precision, boot);
        if unit.is_empty() { amount } else { format!("{amount} {unit}") }
    }

    fn currency_format(&self, boot: Option<&Value>) -> (String, String, bool) {
        let defaults = crate::format::site_sysdefaults();
        let code = self.currency().unwrap_or(&defaults.default_currency);
        let currency = boot.and_then(|boot| boot["docs"].as_array())
            .and_then(|docs| docs.iter().find(|doc| doc["doctype"] == ":Currency" && doc["name"] == code));
        let format = currency.filter(|_| boot.is_some_and(|boot| frappe_truthy(boot["user"]["defaults"].get("use_number_format_from_currency"))))
            .and_then(|currency| currency["number_format"].as_str()).filter(|format| !format.is_empty())
            .or_else(|| boot.and_then(|boot| boot["sysdefaults"]["number_format"].as_str()))
            .unwrap_or(&defaults.number_format);
        if boot.is_some_and(|boot| matches!(boot["sysdefaults"]["hide_currency_symbol"].as_str(), Some("1" | "Yes"))) {
            return (format.into(), String::new(), false);
        }
        let symbol = currency.and_then(|currency| currency["symbol"].as_str()).filter(|symbol| !symbol.is_empty())
            .unwrap_or_else(|| if code == defaults.default_currency && !defaults.currency_symbol.is_empty() { &defaults.currency_symbol } else { code });
        let right = currency.map_or(code == defaults.default_currency && defaults.currency_symbol_on_right,
            |currency| frappe_truthy(currency.get("symbol_on_right")));
        (format.into(), symbol.into(), right)
    }

    fn cards(&self, doctype: &str, boot: Option<&Value>) -> Vec<PartyOverviewCard> {
        let Some(party) = PartyOverview::for_doctype(doctype) else { return Vec::new() };
        if !self.accounts { return Vec::new(); }
        let customer = party.key == "customer";
        let invoice = if customer { "invoice" } else { "bill" };
        let n = |value: &Value| value_as_f64(value).unwrap_or_default();
        let net = &self.sales["position"][party.net];
        let mut cards = vec![if self.loading[Dataset::Position as usize] {
            loading_card(party.net_label)
        } else if self.errors[Dataset::Position as usize] || frappe_truthy(self.sales["errors"].get("position")) {
            overview_card(party.net_label, "—", party.overview_error(), "")
        } else if net.is_null() {
            overview_card(party.net_label, "—", "No data", "")
        } else {
            let count = n(&net["count"]);
            let caption = if count == 0.0 { format!("No {invoice}s in this period") } else { counted(count, invoice) };
            overview_card(party.net_label, self.money0(&net["value"], boot), delta(net, "since last year").unwrap_or(caption), party.analytics)
        }];
        let labels = [party.balance_label, "Overdue", party.advances_label];
        if self.loading[Dataset::Balances as usize] {
            cards.extend(labels.map(loading_card));
        } else if self.errors[Dataset::Balances as usize] {
            let error = if customer { "Could not load receivables" } else { "Could not load payables" };
            cards.extend(labels.map(|label| overview_card(label, "—", error, "")));
        } else if !self.balances.is_null() {
            let outstanding = &self.balances["outstanding"];
            let (unpaid, days) = (n(&outstanding["unpaid_count"]), n(&outstanding["days_to_pay"]));
            let caption = [(unpaid != 0.0).then(|| format!("{unpaid} unpaid")),
                (days != 0.0).then(|| format!("{} to pay", counted(days, "day")))].into_iter().flatten().collect::<Vec<_>>().join(" · ");
            cards.push(overview_card(labels[0], self.money0(&outstanding["value"], boot),
                if caption.is_empty() { "Nothing unpaid" } else { &caption }, party.ledger));
            let overdue = &self.balances["overdue"];
            cards.push(overview_card(labels[1], self.money0(&overdue["value"], boot),
                delta(overdue, "since last month").unwrap_or_else(|| if n(&overdue["value"]) == 0.0 { "Nothing overdue".into() } else { String::new() }), party.ledger));
            let advance = &self.balances["advances"]["value"];
            let (caption, target) = if advance.is_null() {
                ("Not available with your permissions".into(), if customer { party.ledger } else { "" })
            } else if n(advance) == 0.0 {
                ("No unapplied payments".into(), party.ledger)
            } else if unpaid == 0.0 {
                (if customer { "Credit balance, no invoices to apply it to" } else { "Debit balance, no bills to apply it to" }.into(), party.ledger)
            } else {
                let invoices = if unpaid == 1.0 { invoice.into() } else { format!("{invoice}s") };
                if frappe_boot_user_can(boot, "can_write", RECONCILIATION) {
                    (format!("Reconcile with {unpaid} unpaid {invoices}"), RECONCILIATION)
                } else {
                    (format!("Not applied to {unpaid} unpaid {invoices}"), party.ledger)
                }
            };
            let value = if advance.is_null() { "—".into() } else { self.money0(advance, boot) };
            cards.push(overview_card(labels[2], value, caption, target));
        }
        cards
    }

    fn filters(&self, party: &PartyOverview, name: &str, report: &str) -> Option<serde_json::Map<String, Value>> {
        let args = if report == party.analytics {
            let range = &self.sales["period_range"];
            json!({"tree_type": party.doctype, "entity": [name], "doc_type": party.invoice,
                "company": self.company, "from_date": range["from_date"], "to_date": range["to_date"],
                "value_quantity": "Value"})
        } else if report == party.ledger {
            json!({"party_type": party.doctype, "party": name, "company": self.company})
        } else {
            return None;
        };
        args.as_object().cloned()
    }
}

pub(super) fn navigate(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, target: &str, field: &str) {
    let doctype = active_frappe_doctype(state);
    let Some(party) = PartyOverview::for_doctype(doctype) else { return };
    let Some(extras) = state.desk_loads.form_extras.as_ref() else { return };
    let boot = state.frappe_boot.as_ref();
    if field == "party_overview_create" {
        if extras.customer_companies.as_ref().and_then(Value::as_array).is_some_and(Vec::is_empty)
            && empty_actions(doctype, boot).any(|allowed| allowed == target) {
            super::page_head::form_action(app, state, desk, target);
        }
        return;
    }
    let Some(overview) = &extras.party_overview else { return };
    if field == "party_overview_pipeline" {
        let name = &state.frappe_current_document;
        if let Some((_, list, options)) = overview.pipeline(&party, name, boot).into_iter()
            .find(|(card, _, _)| !card.target.is_empty() && card.target == target)
        {
            let filters = options.as_object().unwrap().iter().map(|(key, value)| {
                if value.is_array() { json!([list, key, value[0], value[1]]) } else { json!([list, key, "=", value]) }
            }).collect();
            open_filtered_list(app, state, desk, list, filters);
        }
        return;
    }
    if field == "party_overview_chart" {
        let allowed = app.get_frappe_form_panels().iter().any(|panel| panel.party_overview.charts.iter()
            .any(|chart| chart.target == target && !chart.action.is_empty()));
        if !allowed { return; }
        if target == "Credit Limit" {
            open_credit_prompt(app, state, &overview.company);
            return;
        }
        if target == "Supplier Scorecard" {
            let name = state.frappe_current_document.clone();
            dispatch_navigation_target(app, state, desk, WorkspaceNavigationTarget::DocumentForm { doctype: target.into(), name });
            return;
        }
    } else if target.is_empty() || !overview.cards(doctype, boot).iter().any(|card| card.target == target) {
        return;
    }
    if target == RECONCILIATION {
        let company = overview.company.clone();
        let name = state.frappe_current_document.clone();
        open_reconciliation(app, state, desk, company, party.doctype, name);
    } else if let Some(filters) = overview.filters(&party, &state.frappe_current_document, target) {
        navigate_route(app, state, desk, Route::Report { name: target.into() });
        open_report_async(app, state, desk, target, ReportEntry::Query, filters);
    }
}

fn open_reconciliation(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    company: String, party_type: &'static str, party: String,
) {
    let Some(client) = state.erp_client.clone() else { return };
    navigate_route(app, state, desk, Route::Form { doctype: RECONCILIATION.into(), name: RECONCILIATION.into() });
    app.set_frappe_document_title(RECONCILIATION.into());
    spawn_desk_load(app, &state.desk_loads.form, move || {
        super::payment_reconciliation::from_party(&client, &company, party_type, &party)
    }, |app, state, _, result| match result {
        Ok((document, feedback)) => {
            super::super::form::refresh_frappe_form_with_document(app, state, RECONCILIATION, Some(document));
            if let Some(message) = feedback {
                super::payment_reconciliation::message(app, &message);
            }
        }
        Err(error) => show_frappe_form_error(app, RECONCILIATION, &friendly_message(error.as_ref())),
    });
}

const RECONCILIATION: &str = "Payment Reconciliation";

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{DeskReply, DeskServer};
    use super::*;

    #[test]
    fn party_overview_credit_and_chart_states_use_web_payloads() {
        let server = DeskServer::new(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let payload = match request.route.as_str() {
                "POST /api/method/erpnext.selling.doctype.customer.customer_overview.get_customer_companies" => {
                    assert_eq!(body, json!({"customer":"Buyer"}));
                    json!(["West"])
                }
                "POST /api/method/erpnext.selling.doctype.customer.customer_overview.get_customer_overview" => {
                    assert_eq!(body, json!({"customer":"Buyer","company":"West","period":"Current Fiscal Year"}));
                    json!({"currency":"INR","trend":{"points":[{"month":"2026-03-01","value":150000}],
                        "average":150000,"has_mtd":true}})
                }
                "POST /api/method/erpnext.selling.doctype.customer.customer_overview.get_customer_receivables" => {
                    assert_eq!(body, json!({"customer":"Buyer","company":"West"}));
                    json!({"credit":{"limit":100000,"used":125000},"outstanding":{"value":110000},
                        "overdue":{"value":5000},"ageing":{"total":110000,"overdue":5000,"overdue_pct":4.545,
                        "buckets":[{"label":"1–30","value":5000}]}})
                }
                "POST /api/method/erpnext.selling.doctype.customer.customer_overview.get_customer_transactions" => {
                    assert_eq!(body, json!({"customer":"Buyer","company":"West","doc_type":"All","limit":10}));
                    json!([])
                }
                route => panic!("Unexpected request {route}"),
            };
            DeskReply::json(json!({"message":payload}))
        });
        let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
        let boot = json!({"sysdefaults":{"country":"India","number_format":"#,##,###.##"},
            "user":{"can_read":["Sales Invoice","GL Entry"]},
            "docs":[{"doctype":":Currency","name":"INR","symbol":"₹"}]});
        let (_, overview) = load(&client, "Customer", "Buyer", Some(&boot), None);
        let mut overview = overview.unwrap();
        let charts = |overview: &Overview, can_write| overview.project("Customer", "Buyer", None, Some(&boot), can_write).charts;
        let panels = charts(&overview, true);
        let trend = panels.row_data(0).unwrap();
        assert_eq!(trend.plot.kind, "Area");
        assert_eq!(trend.note, "Avg ₹ 1,50,000 · Mar is month to date");
        assert_eq!(trend.plot.ticks.row_data(4).unwrap(), "₹ 1.4 L");
        assert_eq!(trend.plot.ticks.row_data(5).unwrap(), "₹ 1.5 L");
        let ageing = panels.row_data(1).unwrap();
        assert_eq!(ageing.plot.kind, "Horizontal Bar");
        assert_eq!(ageing.target, "Accounts Receivable");
        assert_eq!(ageing.note, "Overdue ₹ 5,000 · 4.5% of unpaid invoices");
        let credit = panels.row_data(2).unwrap();
        assert_eq!(credit.action, "Edit credit limit");
        assert_eq!(credit.subtitle, "₹1.3 L of ₹1 L used");
        assert!(credit.error);
        assert_eq!(credit.note, "Over credit limit by ₹ 25,000");
        assert_eq!(credit.plot.center, "₹ 1,25,000\nused");
        assert_eq!(credit.plot.categorical.iter().collect::<Vec<_>>(), [1, 2, 4]);
        overview.balances["credit"]["limit"] = json!(0);
        let panel = |overview: &Overview, can_write| charts(overview, can_write).row_data(2).unwrap();
        assert_eq!(panel(&overview, true).status, "No credit limit");
        assert_eq!(panel(&overview, true).action, "Set Credit Limit");
        assert_eq!(panel(&overview, false).action, "");
        overview.balances["credit"]["used"] = Value::Null;
        assert_eq!(panel(&overview, true).status, "Credit usage is unavailable with your permissions.");
        assert_eq!(panel(&overview, true).action, "");
        let mut initial = overview.clone();
        initial.sales = Value::Null;
        initial.loading[0] = true;
        let initial_loading = charts(&initial, true);
        assert_eq!(initial_loading.row_data(0).unwrap().plot.kind, "");
        assert_eq!(initial_loading.row_data(0).unwrap().body_height, 220.0);
        overview.loading[0] = true;
        overview.loading[1] = true;
        let loading = charts(&overview, true);
        assert!(loading.row_data(0).unwrap().loading);
        assert_eq!(loading.row_data(0).unwrap().plot.kind, "Area");
        assert_eq!(loading.row_data(1).unwrap().status, "Loading…");
        assert_eq!(loading.row_data(1).unwrap().plot.kind, "");
        assert_eq!(loading.row_data(1).unwrap().body_height, 180.0);
        assert_eq!(loading.row_data(2).unwrap().status, "Loading…");
        assert_eq!(loading.row_data(2).unwrap().body_height, 280.0);
        assert!(overview.cards("Customer", Some(&boot)).iter().all(|card| card.loading && card.value.is_empty() && card.caption.is_empty()));
        overview.finish(Dataset::Balances, Err(()));
        overview.finish(Dataset::Position, Ok(json!({"errors":{"trend":true}})));
        let failed = charts(&overview, true);
        assert_eq!(failed.row_data(0).unwrap().status, "Could not load sales");
        assert_eq!(failed.row_data(1).unwrap().status, "Could not load receivables");
        assert_eq!(failed.row_data(2).unwrap().status, "Could not load receivables");
    }

    #[test]
    fn party_overview_supplier_charts_open_reports_and_scorecard() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|_| {
            let server = DeskServer::new(|request| {
                let payload = match request.route.as_str() {
                    "POST /api/method/erpnext.buying.doctype.supplier.supplier_overview.get_supplier_companies" => {
                        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"supplier":"Vendor"}));
                        json!(["West"])
                    }
                    "POST /api/method/erpnext.buying.doctype.supplier.supplier_overview.get_supplier_overview" => {
                        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                            json!({"supplier":"Vendor","company":"West","period":"Current Fiscal Year"}));
                        json!({"currency":"USD","trend":{"purchased":10000,"paid":5000,
                            "points":[{"month":"2026-03-01","purchased":10000,"paid":5000}]},
                            "delivery":{"lines":4,"orders":2,"on_time":3,"late":0,"overdue":1,"scorecard":true}})
                    }
                    route if route.ends_with("get_supplier_payables") => {
                        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"supplier":"Vendor","company":"West"}));
                        json!({"ageing":{"total":100,"buckets":[{"label":"1–30","value":100}]}})
                    }
                    route if route.ends_with("get_supplier_transactions") => json!([]),
                    _ => Value::Null,
                };
                DeskReply::json(json!({"message":payload}))
            });
            for (target, expected) in [
                ("Supplier Scorecard", Route::Form { doctype: "Supplier Scorecard".into(), name: "Vendor".into() }),
                ("Purchase Analytics", Route::Report { name: "Purchase Analytics".into() }),
                ("Accounts Payable", Route::Report { name: "Accounts Payable".into() }),
            ] {
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Supplier".into(), name: "Vendor".into() });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes[0] = "Supplier".into();
                    state.frappe_current_document = "Vendor".into();
                    state.frappe_boot = Some(json!({"user":{"can_read":["Purchase Invoice","GL Entry"]}}));
                    let (_, overview) = load(state.erp_client.as_ref().unwrap(), "Supplier", "Vendor", state.frappe_boot.as_ref(), None);
                    let details = overview.as_ref().unwrap().project("Supplier", "Vendor", None, state.frappe_boot.as_ref(), false);
                    let trend = details.charts.row_data(0).unwrap();
                    assert_eq!(trend.note, "Paid USD5 K of USD10 K invoiced · 50%");
                    assert_eq!(trend.plot.kind, "Bar");
                    let delivery = details.charts.row_data(2).unwrap();
                    assert_eq!(delivery.subtitle, "Across 2 purchase orders");
                    assert_eq!(delivery.plot.center, "4\ndeliveries");
                    assert_eq!(delivery.plot.categorical.iter().collect::<Vec<_>>(), [3, 2, 1]);
                    assert_eq!(delivery.action, "Scorecard");
                    fixture.app.set_frappe_form_panels(slint_model(vec![FrappeFormPanel { party_overview: details, ..Default::default() }]));
                    state.desk_loads.form_extras.get_or_insert_with(Default::default).party_overview = overview;
                }
                fixture.app.invoke_frappe_dashboard_create(target.into(), "party_overview_chart".into());
                assert_eq!(fixture.desk.borrow().router.current(), &expected);
            }
        });
    }

    #[test]
    fn party_overview_loads_once_on_its_tab_and_uses_boot_company_count() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|events| {
            for (doctype, count) in [("Customer", 1), ("Supplier", 2), ("Supplier", 0)] {
                let party = PartyOverview::for_doctype(doctype).unwrap();
                let prefix = format!("POST /api/method/{}.", party.prefix);
                let companies_route = format!("{prefix}get_{}_companies", party.key);
                let recent_route = format!("{prefix}get_{}_transactions", party.key);
                let overview_route = format!("{prefix}get_{}_overview", party.key);
                let key = party.key;
                let overview_prefix = prefix.clone();
                let server = DeskServer::new(move |request| {
                    if !request.route.starts_with(&overview_prefix) {
                        return DeskReply::json(json!({"message": {}}));
                    }
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let message = if request.route == companies_route {
                        assert_eq!(args, json!({(key): "PARTY"}));
                        json!(["West"])
                    } else if request.route == recent_route {
                        assert_eq!(args, json!({(key):"PARTY","company":"West","doc_type":"All","limit":10}));
                        json!([{"doctype":"Payment Entry","name":"PAY-1","status":"Submitted"}])
                    } else {
                        assert_eq!(request.route, overview_route);
                        assert_eq!(args, json!({(key):"PARTY","company":"West","period":"Current Fiscal Year"}));
                        json!({"pipeline": {}})
                    };
                    DeskReply::json(json!({"message":message}))
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "PARTY".into() });
                let overview_reads = || server.requests.lock().unwrap().iter()
                    .filter(|request| request.route.starts_with(&prefix)).count();
                let select = |tab| {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_active_tab = tab;
                    repaint_frappe_form(&fixture.app, &mut state);
                    crate::frappe_core::form::show_party_overview(&fixture.app, &mut state);
                };
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_current_document = "PARTY".into();
                    state.frappe_doctypes[0] = doctype.into();
                    state.frappe_current_document_payload = Some(json!({"doctype":doctype,"name":"PARTY","party_name":"Counterparty"}));
                    state.frappe_metadata.insert(doctype.into(), json!({"docs":[{"doctype":"DocType","name":doctype,"fields":[
                        {"fieldname":"overview_tab","fieldtype":"Tab Break","label":"Overview"},
                        {"fieldname":"overview_html","fieldtype":"HTML"},
                        {"fieldname":"details_tab","fieldtype":"Tab Break","label":"Details"},
                        {"fieldname":"party_name","fieldtype":"Data","label":"Name"}
                    ]}]}));
                    let docs: Vec<_> = (0..count).map(|i| json!({"doctype":":Company","name":format!("Company {i}")})).collect();
                    state.frappe_boot = Some(json!({"docs":docs}));
                    state.desk_loads.form_extras = Some(Default::default());
                }
                select(1);
                assert_eq!(fixture.app.get_frappe_form_panels().row_count(), 0);
                assert!(fixture.state.borrow().desk_loads.form_extras.as_ref().unwrap().party_overview_request.is_none());
                assert_eq!(overview_reads(), 0);
                select(0);
                events.until("recent transactions", || fixture.app.get_frappe_form_panels().row_data(0)
                    .is_some_and(|panel| panel.party_overview.recent.row_count() == 1 && !panel.party_overview.pipeline_status.is_empty()));
                let panel = fixture.app.get_frappe_form_panels().row_data(0).unwrap().party_overview;
                assert_eq!(panel.show_company, count != 1);
                assert_eq!(panel.companies.row_count(), 1);
                assert_eq!(panel.recent.row_data(0).unwrap().status_theme, "blue");
                select(1);
                select(0);
                assert_eq!(overview_reads(), 3);
            }
        });
    }

    #[test]
    fn party_dashboard_indicators_use_two_company_columns() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
            let fixture = DeskFixture::saved_form(&server.url);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Supplier".into();
                state.frappe_metadata.insert("Supplier".into(), json!({"docs": [{
                    "doctype": "DocType", "name": "Supplier", "fields": [], "__dashboard": {}
                }]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Supplier", "name": "Vendor", "docstatus": 0,
                    "__onload": {"dashboard_info": [
                        {"company": "East", "currency": "USD", "billing_this_year": 120000,
                            "balance_label": "Total Unpaid", "balance_amount": 2400},
                        {"company": "West", "currency": "USD", "billing_this_year": 80000,
                            "balance_label": "Total Advance Paid", "balance_amount": 500},
                    ]}
                }));
                state.desk_loads.form_extras = Some(Default::default());
                crate::frappe_core::form::render_frappe_form(&fixture.app, &mut state, false);
            }
            let items = fixture.app.get_frappe_dashboard_indicators();
            assert_eq!(items.row_count(), 6);
            let east = items.row_data(0).unwrap();
            let west = items.row_data(3).unwrap();
            assert_eq!((east.text.as_str(), east.x, east.width), ("East", 15.0, 330.0));
            assert_eq!((west.text.as_str(), west.x, west.y), ("West", 375.0, east.y));
            let east_billing = items.row_data(1).unwrap();
            let east_balance = items.row_data(2).unwrap();
            assert!(east_billing.text.starts_with("Annual Billing: "));
            assert!(east_billing.text.contains("120,000"));
            assert_eq!(east_billing.color, "blue");
            assert!(east_balance.text.starts_with("Total Unpaid: "));
            assert_eq!(east_balance.color, "orange");
            assert_eq!(east_billing.y, east.y + 24.0);
            assert_eq!(east_balance.y, east_billing.y + 29.0);
            assert_eq!(items.row_data(5).unwrap().color, "green");
            let groups = fixture.app.get_frappe_dashboard_groups();
            assert!(groups.iter().any(|group| group.label == "Stats"));
        });
    }

    #[test]
    fn customer_dashboard_indicators_are_loyalty_rows() {
        let document = json!({"__onload": {"dashboard_info": [
            {"company": "East", "billing_this_year": 120000, "balance_amount": 2400, "loyalty_points": 25},
            {"company": "West", "billing_this_year": 80000, "balance_amount": 500, "loyalty_points": 12},
        ]}});
        let (items, _) = dashboard_indicators("Customer", &document, 0.0, 0.0, 720.0);
        let rows: Vec<_> = items.iter().map(|item| (item.text.to_string(), item.x, item.width)).collect();
        assert_eq!(rows, [
            ("Loyalty Points (East): 25".into(), 15.0, 330.0),
            ("Loyalty Points (West): 12".into(), 375.0, 330.0),
        ]);
        assert!(items.iter().all(|item| item.color == "blue"));
    }

    #[test]
    fn party_overview_recent_status_themes_match_desk() {
        for (theme, statuses) in [
            ("green", &["Paid", "Completed"][..]),
            ("blue", &["Submitted", "To Bill"]),
            ("orange", &["Unpaid", "Partly Paid", "Partly Billed", "To Deliver", "To Deliver and Bill",
                "To Receive", "To Receive and Bill", "To Pay"]),
            ("red", &["Overdue"]),
            ("gray", &["Return", "Closed", "Draft", ""]),
        ] {
            for status in statuses {
                assert_eq!(status_theme(status), theme, "{status}");
            }
        }
    }

    #[test]
    fn party_overview_changes_company_period_and_recent_type_independently() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|events| {
            let profile = env::temp_dir().join(format!("khitmee-overview-test-{}", crate::new_client_voucher_id()));
            env::set_var("KHITMEE_STATE_DIR", &profile);
            for (doctype, key, invoice, order, balance, trend) in [
                ("Customer", "customer", "Sales Invoice", "Sales Order", "receivables", json!({"value": 12})),
                ("Supplier", "supplier", "Purchase Invoice", "Purchase Order", "payables", json!({"purchased": 12, "paid": 4})),
            ] {
                let server = DeskServer::new(move |request| {
                    if !request.route.contains("_overview.get_") { return DeskReply::json(json!({"message": []})); }
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let message = if request.route.ends_with("_companies") {
                        json!(["East", "West"])
                    } else if request.route.ends_with("_overview") {
                        let mut point = trend.clone();
                        point["month"] = json!("2026-09-01");
                        json!({"pipeline": {"quotations": {"count": 1, "value": 50},
                            "billing": {"count": 2, "value": 1500, "orders": ["PO-1", "PO-2"]}},
                            "trend": {"points": [point]}, "period_range": {
                            "from_date": "2026-09-01", "to_date": "2026-09-30"
                        }})
                    } else if request.route.ends_with("_transactions") {
                        json!([{"name": args["doc_type"], "doctype": invoice, "type_label": "Invoice", "amount": 12}])
                    } else {
                        json!({"currency": "USD", "outstanding": {"value": 20}})
                    };
                    DeskReply::json(json!({"message": message}))
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "PARTY".into() });
                let current = |state: &PilotState| state.desk_loads.form_extras.as_ref().unwrap().party_overview.clone().unwrap();
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_current_document = "PARTY".into();
                    state.frappe_current_document_payload = Some(json!({"doctype": doctype, "name": "PARTY"}));
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [{
                        "name": doctype, "doctype": "DocType", "fields": [
                            {"fieldname": "overview_tab", "fieldtype": "Tab Break", "label": "Overview"},
                            {"fieldname": "overview_html", "fieldtype": "HTML"},
                        ],
                    }]}));
                    state.frappe_boot = Some(json!({"user": {"can_read": [invoice, "GL Entry", order]}}));
                    let (companies, overview) = load(state.erp_client.as_ref().unwrap(), doctype, "PARTY", state.frappe_boot.as_ref(), None);
                    let extras = state.desk_loads.form_extras.get_or_insert_with(Default::default);
                    extras.customer_companies = companies;
                    extras.party_overview = overview;
                }
                let change = |field: &str, value: &str| fixture.app.invoke_frappe_party_overview_changed(field.into(), value.into());
                let snapshot = || current(&fixture.state.borrow());
                let panel = || fixture.app.get_frappe_form_panels().iter()
                    .find(|panel| panel.kind == "party-overview").unwrap().party_overview;
                change("company", "West");
                events.until("company data", || snapshot().loading == [false; 3]);
                assert!(snapshot().sales["trend"].is_object()
                    && snapshot().balances["outstanding"].is_object() && snapshot().recent.is_array());
                assert_eq!(panel().company, "West");
                change("period", "This Quarter");
                assert!(panel().position.row_data(0).unwrap().loading);
                assert!(panel().pipeline.row_data(0).unwrap().loading);
                assert!(panel().charts.row_data(0).unwrap().loading);
                assert!(panel().period_range.is_empty());
                events.until("period data", || !snapshot().loading[Dataset::Position as usize]);
                assert_eq!(panel().period, "This Quarter");
                assert_eq!(panel().period_range, "1 Sep – 30 Sep 2026");
                assert_eq!(panel().charts.row_data(0).unwrap().plot.labels.row_data(0).unwrap(), "Sep 2026");
                assert_eq!(snapshot().balances["outstanding"]["value"], 20);
                change("doc_type", order);
                events.until("type data", || snapshot().recent[0]["name"] == order);
                assert_eq!(panel().recent.row_data(0).unwrap().name, order);

                let client = fixture.state.borrow().erp_client.clone().unwrap();
                let boot = fixture.state.borrow().frappe_boot.clone();
                let (_, refreshed) = load(&client, doctype, "PARTY", boot.as_ref(), Some(&snapshot()));
                assert_eq!(refreshed.unwrap().project(doctype, "PARTY", None, None, false).doc_type, order);
                let (_, reopened) = load(&client, doctype, "NEXT", boot.as_ref(), None);
                let reopened = reopened.unwrap().project(doctype, "PARTY", None, None, false);
                assert_eq!((reopened.company.as_str(), reopened.period.as_str(), reopened.doc_type.as_str()),
                    ("West", "This Quarter", "All Document Types"));

                let requests = server.requests.lock().unwrap();
                let payloads = |suffix: &str| requests.iter().filter(|request| request.route.ends_with(suffix))
                    .map(|request| serde_json::from_str::<Value>(&request.body).unwrap()).collect::<Vec<_>>();
                assert_eq!(payloads(&format!("get_{key}_companies")), [json!({(key): "PARTY"}), json!({(key): "PARTY"}), json!({(key): "NEXT"})]);
                assert_eq!(payloads(&format!("get_{key}_overview")), [
                    json!({(key): "PARTY", "company": "East", "period": "Current Fiscal Year"}),
                    json!({(key): "PARTY", "company": "West", "period": "Current Fiscal Year"}),
                    json!({(key): "PARTY", "company": "West", "period": "This Quarter"}),
                    json!({(key): "PARTY", "company": "West", "period": "This Quarter"}),
                    json!({(key): "NEXT", "company": "West", "period": "This Quarter"}),
                ]);
                assert_eq!(payloads(&format!("get_{key}_{balance}")), [
                    json!({(key): "PARTY", "company": "East"}), json!({(key): "PARTY", "company": "West"}),
                    json!({(key): "PARTY", "company": "West"}),
                    json!({(key): "NEXT", "company": "West"}),
                ]);
                assert_eq!(payloads(&format!("get_{key}_transactions")), [
                    json!({(key): "PARTY", "company": "East", "doc_type": "All", "limit": 10}),
                    json!({(key): "PARTY", "company": "West", "doc_type": "All", "limit": 10}),
                    json!({(key): "PARTY", "company": "West", "doc_type": order, "limit": 10}),
                    json!({(key): "PARTY", "company": "West", "doc_type": order, "limit": 10}),
                    json!({(key): "NEXT", "company": "West", "doc_type": "All", "limit": 10}),
                ]);
                drop(requests);
                assert_eq!(panel().pipeline.row_count(), 1);
                let card = panel().pipeline.row_data(0).unwrap();
                assert_eq!(card.label, "Pending Billing");
                assert_eq!(card.caption, if key == "customer" { "2 orders · not fully billed" } else { "2 orders · received, not billed" });
                fixture.app.invoke_frappe_dashboard_create(card.target, "party_overview_pipeline".into());
                assert_eq!(fixture.desk.borrow().router.current(), &Route::List { doctype: order.into() });
                let expected = if key == "customer" {
                    json!([[order, "company", "=", "West"], [order, "customer", "=", "PARTY"], [order, "docstatus", "=", 1],
                        [order, "per_billed", "<", 100], [order, "status", "not in", ["Closed", "Completed", "On Hold"]]])
                } else {
                    json!([[order, "company", "=", "West"], [order, "name", "in", ["PO-1", "PO-2"]]])
                };
                assert_eq!(json!(fixture.state.borrow().frappe_list_route_filters), expected);
            }
            std::fs::remove_dir_all(profile).unwrap();
        });
    }

    #[test]
    fn party_overview_loads_cards_and_builds_desk_report_filters() {
        for (doctype, invoice, metric, report) in [
            ("Customer", "Sales Invoice", "net_sales", "Sales Analytics"),
            ("Supplier", "Purchase Invoice", "net_purchases", "Purchase Analytics"),
        ] {
            let key = doctype.to_ascii_lowercase();
            let server_key = key.clone();
            let server = DeskServer::new(move |request| {
                let args: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(args[server_key.as_str()], "PARTY");
                let message = if request.route.ends_with("_companies") {
                    assert_eq!(args.as_object().unwrap().len(), 1);
                    json!(["Other", "ACME"])
                } else {
                    assert_eq!(args["company"], "ACME");
                    if request.route.ends_with("_overview") {
                        assert_eq!(args["period"], "Current Fiscal Year");
                        json!({"currency":"USD","position":{(metric):{"value":12300,"count":1}},
                            "period_range":{"from_date":"2026-01-01","to_date":"2026-12-31"}})
                    } else if request.route.ends_with("_transactions") {
                        assert_eq!(args["doc_type"], "All");
                        assert_eq!(args["limit"], 10);
                        json!([])
                    } else {
                        assert!(request.route.ends_with("_receivables") || request.route.ends_with("_payables"));
                        assert_eq!(args.as_object().unwrap().len(), 2);
                        json!({"currency":"USD", "outstanding":{"value":200,"unpaid_count":2,"days_to_pay":1}, "overdue":{"value":0}, "advances":{"value":25}})
                    }
                };
                DeskReply::json(json!({"message":message}))
            });
            let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
            let boot = json!({"user":{"can_read":[invoice,"GL Entry"],"defaults":{"company":["ACME"]}}});
            let (_, overview) = load(&client, doctype, "PARTY", Some(&boot), None);
            let mut overview = overview.unwrap();
            let party = PartyOverview::for_doctype(doctype).unwrap();
            let cards = overview.project(doctype, "PARTY", None, Some(&boot), false).position;
            assert_eq!(cards.row_count(), 4);
            let net = cards.row_data(0).unwrap();
            assert_eq!((net.label.as_str(), net.value.as_str(), net.target.as_str()), (party.net_label, "USD 12,300", report));
            assert_eq!(net.caption, if doctype == "Customer" { "1 invoice" } else { "1 bill" });
            assert_eq!(cards.row_data(1).unwrap().caption, "2 unpaid · 1 day to pay");
            assert_eq!(cards.row_data(2).unwrap().caption, "Nothing overdue");
            assert_eq!(cards.row_data(3).unwrap().caption, if doctype == "Customer" { "Not applied to 2 unpaid invoices" } else { "Not applied to 2 unpaid bills" });
            let filters = overview.filters(&party, "PARTY", report).unwrap();
            assert_eq!(Value::Object(filters), json!({"tree_type":doctype,"entity":["PARTY"],"doc_type":invoice,
                "company":"ACME","from_date":"2026-01-01","to_date":"2026-12-31","value_quantity":"Value"}));
            overview.balances["advances"]["value"] = json!(0);
            assert_eq!(overview.cards(doctype, Some(&boot))[3].caption, "No unapplied payments");
            overview.balances["advances"]["value"] = Value::Null;
            let advances = overview.cards(doctype, Some(&boot)).pop().unwrap();
            assert_eq!(advances.caption, "Not available with your permissions");
            assert_eq!(advances.target, if doctype == "Customer" { "Accounts Receivable" } else { "" });
            overview.finish(Dataset::Balances, Ok(Value::Null));
            overview.finish(Dataset::Position, Err(()));
            let details = overview.project(doctype, "PARTY", None, Some(&boot), false);
            assert_eq!(details.position.row_count(), 1);
            assert_eq!(details.position.row_data(0).unwrap().caption, party.overview_error());
            assert_eq!(details.pipeline_status, party.overview_error());
        }
    }

    #[test]
    fn party_overview_no_activity_creates_through_the_party_make_methods() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|events| {
            for (doctype, target, denied) in [("Customer", "Quotation", "Sales Order"),
                ("Supplier", "Request for Quotation", "Purchase Order")] {
                let server = DeskServer::new(|request| {
                    if request.route.ends_with("make_mapped_doc") {
                        assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                            "method": "erpnext.selling.doctype.customer.customer.make_quotation",
                            "source_name": "PARTY", "args": "", "selected_children": "{}",
                        }));
                        return DeskReply::json(json!({"message": {"doctype": "Quotation", "party_name": "PARTY"}}));
                    }
                    DeskReply::json(json!({"message": []}))
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "PARTY".into() });
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into(), target.into()];
                    state.frappe_current_document = "PARTY".into();
                    state.frappe_current_document_payload = Some(json!({"doctype": doctype, "name": "PARTY"}));
                    state.frappe_boot = Some(json!({"user": {"can_create": [target]}}));
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [{"doctype": "DocType", "name": doctype,
                        "fields": [{"fieldname": "overview_html", "fieldtype": "HTML"}]}]}));
                    state.frappe_metadata.insert(target.into(), json!({"docs": [{"doctype": "DocType", "name": target, "fields": []}]}));
                    let (companies, _) = load(state.erp_client.as_ref().unwrap(), doctype, "PARTY", state.frappe_boot.as_ref(), None);
                    state.desk_loads.form_extras.get_or_insert_with(Default::default).customer_companies = companies;
                    repaint_frappe_form(&fixture.app, &mut state);
                }
                let panel = fixture.app.get_frappe_form_panels().row_data(0).unwrap();
                assert_eq!(panel.title, "No activity yet");
                assert_eq!(panel.actions.row_count(), 1);
                let action = panel.actions.row_data(0).unwrap();
                assert_eq!(action.label, format!("New {target}"));
                fixture.app.invoke_frappe_dashboard_create(denied.into(), action.field.clone());
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { .. }));
                fixture.app.invoke_frappe_dashboard_create(action.target, action.field);
                events.until(target, || matches!(fixture.desk.borrow().router.current(), Route::NewForm { doctype } if doctype == target));
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                if doctype == "Customer" { assert_eq!(doc["party_name"], "PARTY"); }
                else { assert_eq!(doc["suppliers"][0]["supplier"], "PARTY"); }
            }
        });
    }

    #[test]
    fn party_overview_shortcut_loads_payment_reconciliation_for_the_selected_party() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|events| {
            const LOADER: &str = "POST /api/method/frappe.desk.form.load.getdoc";
            const ACCOUNT: &str = "POST /api/method/erpnext.accounts.party.get_party_account";
            let server = DeskServer::new(|request| match request.route.as_str() {
                LOADER => DeskReply::json(json!({"docs": [{
                    "doctype": RECONCILIATION, "name": RECONCILIATION, "company": "Previous Company",
                    "invoices": [{"invoice_number": "STALE"}],
                }]})),
                ACCOUNT => DeskReply::json(json!({"message": ["Debtors - West", "Advances - West"]})),
                route if route.ends_with("get_customer_companies") => DeskReply::json(json!({"message": ["West"]})),
                route if route.ends_with("get_customer_receivables") => DeskReply::json(json!({"message": {
                    "currency": "USD", "advances": {"value": 30}, "outstanding": {"unpaid_count": 2},
                }})),
                "POST /api/method/run_doc_method" => {
                    let url = reqwest::Url::parse(&format!("http://fixture/?{}", request.body)).unwrap();
                    let form: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
                    if form["method"] == "is_auto_process_enabled" { return DeskReply::json(json!({"message": 0})); }
                    assert_eq!(form["method"], "get_unreconciled_entries");
                    let mut doc: Value = serde_json::from_str(&form["docs"]).unwrap();
                    assert_eq!(doc["company"], "West");
                    assert_eq!(doc["party_type"], "Customer");
                    assert_eq!(doc["party"], "Cust-A");
                    assert_eq!(doc["receivable_payable_account"], "Debtors - West");
                    assert_eq!(doc["default_advance_account"], "Advances - West");
                    assert_eq!(doc["invoices"], json!([]));
                    doc["invoices"] = json!([{"invoice_number": "INV-001"}]);
                    doc["payments"] = json!([{"reference_name": "PAY-001"}]);
                    DeskReply::json(json!({"docs": [doc]}))
                }
                _ => DeskReply::json(json!({"message": {}})),
            });
            let route = Route::Form { doctype: "Customer".into(), name: "Cust-A".into() };
            let fixture = DeskFixture::signed_in(&server.url, route.clone());
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Customer".into()];
                state.frappe_current_document = "Cust-A".into();
                state.frappe_boot = Some(json!({"user": {
                    "can_read": ["Sales Invoice", "GL Entry"], "can_write": [RECONCILIATION],
                }}));
                state.frappe_metadata.insert(RECONCILIATION.into(), json!({"docs": [{
                    "name": RECONCILIATION, "doctype": "DocType", "issingle": 1, "fields": [],
                }]}));
                let (_, overview) = load(state.erp_client.as_ref().unwrap(), "Customer", "Cust-A", state.frappe_boot.as_ref(), None);
                let overview = overview.unwrap();
                let card = overview.cards("Customer", state.frappe_boot.as_ref()).pop().unwrap();
                assert_eq!(card.target, RECONCILIATION);
                assert_eq!(card.caption, "Reconcile with 2 unpaid invoices");
                assert_eq!(overview.cards("Customer", None).last().unwrap().target, "Accounts Receivable");
                state.desk_loads.form_extras.get_or_insert_with(Default::default).party_overview = Some(overview);
            }
            fixture.app.invoke_frappe_dashboard_create(RECONCILIATION.into(), "party_overview".into());
            events.until("reconciliation invoices", || fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["invoices"][0]["invoice_number"] == "INV-001"));
            assert_eq!(fixture.desk.borrow().router.current(), &Route::Form {
                doctype: RECONCILIATION.into(), name: RECONCILIATION.into(),
            });
            assert_eq!(fixture.desk.borrow().router.previous(), Some(&route));
            let requests = server.requests.lock().unwrap();
            let request = requests.iter().find(|request| request.route == ACCOUNT).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "company": "West", "party_type": "Customer", "party": "Cust-A", "include_advance": 1,
            }));
        });
    }
}
