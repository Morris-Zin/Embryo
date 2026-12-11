use super::*;
use khitmee_erp::report::{ReportChart, ReportChartDataset};
use serde_json::{Value, json};

const PERIODS: &[&str] = &["Current Fiscal Year", "Last 12 Months", "This Quarter", "Last Fiscal Year"];

#[derive(Clone, Copy)]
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
    fn transaction_types(&self) -> &'static [&'static str] {
        if self.doctype == "Customer" {
            &["All Document Types", "Sales Invoice", "Sales Order", "Payment Entry"]
        } else {
            &["All Document Types", "Purchase Invoice", "Purchase Order", "Purchase Receipt", "Payment Entry"]
        }
    }

    fn fetch(&self, client: &ErpClient, name: &str, overview: &Overview, dataset: Dataset) -> Value {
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
        client.post_method(&format!("{}.{method}", self.prefix), &args).unwrap_or_else(|_| {
            if matches!(dataset, Dataset::Recent) { json!("Could not load recent transactions") }
            else { Value::Null }
        })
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
}

pub(in crate::frappe_core) fn load(
    client: &ErpClient, doctype: &str, name: &str, boot: Option<&Value>,
) -> (Option<Value>, Option<Overview>) {
    let Some(party) = PartyOverview::for_doctype(doctype) else { return (None, None) };
    let args = json!({(party.key): name});
    let endpoint = |method: &str| format!("{}.{method}", party.prefix);
    let companies = client.post_method(&endpoint(&format!("get_{}_companies", party.key)), &args).ok();
    let company = companies.as_ref().and_then(Value::as_array).and_then(|companies| {
        let default = boot.and_then(|boot| boot["user"]["defaults"].get("Company").or_else(|| boot["user"]["defaults"].get("company")));
        let default = default.and_then(|value| value.as_array().and_then(|items| items.first()).or(Some(value)))
            .and_then(Value::as_str);
        default.filter(|default| companies.iter().any(|company| company == *default))
            .or_else(|| companies.first().and_then(Value::as_str))
    });
    let Some(company) = company else { return (companies, None) };
    let accounts = [party.invoice, "GL Entry"].iter()
        .all(|doctype| frappe_boot_user_can(boot, "can_read", doctype));
    let mut overview = Overview { company: company.into(), period: PERIODS[0].into(), doc_type: "All".into(),
        accounts, sales: Value::Null, balances: Value::Null, recent: Value::Null };
    overview.sales = party.fetch(client, name, &overview, Dataset::Position);
    if accounts {
        overview.balances = party.fetch(client, name, &overview, Dataset::Balances);
    }
    overview.recent = party.fetch(client, name, &overview, Dataset::Recent);
    (companies, Some(overview))
}

fn period_range(range: &Value) -> String {
    let date = |field: &str| chrono::NaiveDate::parse_from_str(range[field].as_str()?, "%Y-%m-%d").ok();
    let (Some(from), Some(to)) = (date("from_date"), date("to_date")) else { return String::new() };
    use chrono::Datelike;
    let from_format = if from.year() == to.year() { "%-d %b" } else { "%-d %b %Y" };
    format!("{} – {}", from.format(from_format), to.format("%-d %b %Y"))
}

fn plot(title: &str, kind: &str, rows: &Value, x: &str, series: &[(&str, &str)]) -> Option<ReportChartPlot> {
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
    Some(crate::frappe_report::chart::project(&ReportChart {
        title: title.into(), chart_type: kind.into(), labels, datasets, colors: Vec::new(), options: Default::default(),
    }))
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
    let form = state.desk_loads.form.current();
    for &dataset in datasets {
        *overview.data_mut(dataset) = Value::Null;
        let (client, overview, name) = (client.clone(), overview.clone(), state.frappe_current_document.clone());
        let doctype = party.doctype;
        spawn_desk_background(app, &state.desk_loads.party_overview[dataset as usize], move || {
            PartyOverview::for_doctype(doctype).unwrap().fetch(&client, &name, &overview, dataset)
        }, move |app, state, _, data| {
            if !state.desk_loads.form.is_current(form) { return; }
            if let Some(overview) = state.desk_loads.form_extras.as_mut().and_then(|extras| extras.party_overview.as_mut()) {
                *overview.data_mut(dataset) = data;
                repaint_frappe_form(app, state);
            }
        });
    }
    repaint_frappe_form(app, state);
}

impl Overview {
    fn data_mut(&mut self, dataset: Dataset) -> &mut Value {
        match dataset {
            Dataset::Position => &mut self.sales,
            Dataset::Balances => &mut self.balances,
            Dataset::Recent => &mut self.recent,
        }
    }

    pub(in crate::frappe_core) fn project(&self, doctype: &str, companies: Option<&Value>) -> PartyOverviewDetails {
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
            status: row["status"].as_str().unwrap_or_default().into(), amount: money(&row["amount"]),
            outstanding: if crate::frappe_report::format::value_as_f64(&row["outstanding"]).is_some_and(|value| value > 0.0) {
                money(&row["outstanding"])
            } else { "—".into() },
        })).collect();
        PartyOverviewDetails {
            companies: slint_model(companies.and_then(Value::as_array).into_iter().flatten()
                .filter_map(Value::as_str).map(Into::into).collect()),
            company: self.company.as_str().into(), period: self.period.as_str().into(),
            periods: if self.accounts { model(PERIODS) } else { Default::default() },
            period_label: if doctype == "Customer" { "Sales Period" } else { "Purchase Period" }.into(),
            period_range: period_range(&self.sales["period_range"]).into(),
            doc_types: model(party.transaction_types()),
            doc_type: if self.doc_type == "All" { "All Document Types" } else { &self.doc_type }.into(),
            outstanding_label: party.balance_label.into(), recent: slint_model(rows),
            recent_status: if self.recent.is_null() { "Loading recent transactions…" }
                else { self.recent.as_str().unwrap_or("No transactions yet") }.into(),
            charts: slint_model(self.charts(doctype)), actions: Default::default(),
        }
    }

    fn charts(&self, doctype: &str) -> Vec<ReportChartPlot> {
        let trend = &self.sales["trend"]["points"];
        let ageing = &self.balances["ageing"]["buckets"];
        let mut charts = if doctype == "Customer" {
            vec![
                plot("Monthly Sales Trend", "line", trend, "month", &[("Net Sales", "value")]),
                plot("Receivables Ageing", "bar", ageing, "label", &[("Outstanding", "value")]),
            ]
        } else {
            let delivery = &self.sales["delivery"];
            let slices = json!([
                {"label": "On time", "value": delivery["on_time"]},
                {"label": "Received late", "value": delivery["late"]},
                {"label": "Overdue", "value": delivery["overdue"]},
            ]);
            vec![
                plot("Purchases vs Payments", "bar", trend, "month", &[("Purchased", "purchased"), ("Paid", "paid")]),
                plot("Payables Ageing", "bar", ageing, "label", &[("Outstanding", "value")]),
                plot("Delivery Performance", "donut", &slices, "label", &[("Deliveries", "value")]),
            ]
        };
        if doctype == "Customer" {
            let n = |field: &Value| crate::frappe_report::format::value_as_f64(field).unwrap_or_default().max(0.0);
            let used = n(&self.balances["credit"]["used"]);
            let limit = n(&self.balances["credit"]["limit"]);
            let receivable = n(&self.balances["outstanding"]["value"]).min(used);
            let overdue = n(&self.balances["overdue"]["value"]).min(receivable);
            if limit > 0.0 && !self.balances["credit"]["used"].is_null() {
                let slices = json!([
                    {"label": "Overdue", "value": overdue}, {"label": "Not due", "value": receivable - overdue},
                    {"label": "Unbilled orders", "value": used - receivable}, {"label": "Available", "value": (limit - used).max(0.0)},
                ]);
                charts.push(plot("Credit Limit", "donut", &slices, "label", &[("Credit", "value")]));
            }
        }
        charts.into_iter().flatten().collect()
    }
}

impl Overview {
    pub(in crate::frappe_core) fn cards(&self, doctype: &str, boot: Option<&Value>) -> Vec<(String, &'static str)> {
        let Some(party) = PartyOverview::for_doctype(doctype) else { return Vec::new() };
        let can_reconcile = frappe_boot_user_can(boot, "can_write", RECONCILIATION)
            && crate::frappe_report::format::value_as_f64(&self.balances["advances"]["value"]).is_some_and(|value| value != 0.0)
            && crate::frappe_report::format::value_as_f64(&self.balances["outstanding"]["unpaid_count"]).is_some_and(|value| value > 0.0);
        let advance_target = if can_reconcile { RECONCILIATION } else { party.ledger };
        [
            (party.net_label, &self.sales["position"][party.net], party.analytics, &self.sales),
            (party.balance_label, &self.balances["outstanding"], party.ledger, &self.balances),
            ("Overdue", &self.balances["overdue"], party.ledger, &self.balances),
            (party.advances_label, &self.balances["advances"], advance_target, &self.balances),
        ].into_iter().filter_map(|(label, card, report, source)| {
            let value = crate::frappe_report::format::value_as_f64(card.get("value")?)?;
            let currency = source["currency"].as_str().unwrap_or_default();
            let suffix = if report == RECONCILIATION { " · Reconcile" } else { "" };
            Some((format!("{label} {currency} {value:.0}{suffix}"), report))
        }).collect()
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

pub(super) fn navigate(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, report: &str) {
    let doctype = active_frappe_doctype(state);
    let Some(party) = PartyOverview::for_doctype(doctype) else { return };
    let Some(overview) = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.party_overview.as_ref())
    else { return };
    if !overview.cards(doctype, state.frappe_boot.as_ref()).iter().any(|(_, target)| *target == report) {
        return;
    }
    if report == RECONCILIATION {
        let company = overview.company.clone();
        let name = state.frappe_current_document.clone();
        open_reconciliation(app, state, desk, company, party.doctype, name);
    } else if let Some(filters) = overview.filters(&party, &state.frappe_current_document, report) {
        open_report_async(app, state, desk, report, ReportEntry::Query, filters);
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
        reconciliation_document(&client, &company, party_type, &party)
    }, |app, state, _, result| match result {
        Ok((document, feedback)) => {
            super::super::form::refresh_frappe_form_with_document(app, state, RECONCILIATION, Some(document));
            if let Some(message) = feedback {
                show_alert(message, "orange");
            }
        }
        Err(error) => show_frappe_form_error(app, RECONCILIATION, &friendly_message(error.as_ref())),
    });
}

const RECONCILIATION: &str = "Payment Reconciliation";

fn reconciliation_document(
    client: &ErpClient, company: &str, party_type: &str, party: &str,
) -> khitmee_erp::ErpResult<(Value, Option<String>)> {
    let mut doc = client.load_single_doc(RECONCILIATION)?.doc;
    if doc["doctype"] != RECONCILIATION || doc["name"] != RECONCILIATION {
        return Err("Desk did not return the Payment Reconciliation form".into());
    }
    doc["company"] = company.into();
    doc["party_type"] = party_type.into();
    doc["party"] = party.into();
    for field in ["invoices", "payments", "allocation"] {
        doc[field] = json!([]);
    }
    doc["receivable_payable_account"] = "".into();
    doc["default_advance_account"] = "".into();
    let result = (|| -> khitmee_erp::ErpResult<Option<Value>> {
        let accounts = client.post_method("erpnext.accounts.party.get_party_account", &json!({
            "company": company, "party_type": party_type, "party": party, "include_advance": 1,
        }))?;
        let account = accounts.as_str().or_else(|| accounts[0].as_str()).unwrap_or_default();
        doc["receivable_payable_account"] = account.into();
        doc["default_advance_account"] = accounts[1].as_str().unwrap_or_default().into();
        if account.is_empty() {
            return Ok(None);
        }
        client.update_draft_from_document_method(&doc, "get_unreconciled_entries").map(Some)
    })();
    match result {
        Ok(Some(doc)) => {
            let has = |key: &str| doc[key].as_array().is_some_and(|rows| !rows.is_empty());
            let message = match (has("invoices"), has("payments")) {
                (false, false) => Some("No Unreconciled Invoices and Payments found for this party and account"),
                (false, true) => Some("No Outstanding Invoices found for this party"),
                (true, false) => Some("No Unreconciled Payments found for this party"),
                _ => None,
            };
            Ok((doc, message.map(str::to_owned)))
        }
        Ok(None) => Ok((doc, None)),
        Err(error) => Ok((doc, Some(friendly_message(error.as_ref())))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{DeskReply, DeskServer};
    use super::*;

    #[test]
    fn party_overview_changes_company_period_and_recent_type_independently() {
        use super::super::desktop_test_support::{run_ui, DeskFixture};
        run_ui(|events| {
            for (doctype, key, invoice, order, balance, trend) in [
                ("Customer", "customer", "Sales Invoice", "Sales Order", "receivables", json!({"value": 12})),
                ("Supplier", "supplier", "Purchase Invoice", "Purchase Order", "payables", json!({"purchased": 12, "paid": 4})),
            ] {
                let server = DeskServer::new(move |request| {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    let message = if request.route.ends_with("_companies") {
                        json!(["East", "West"])
                    } else if request.route.ends_with("_overview") {
                        let mut point = trend.clone();
                        point["month"] = json!("2026-09-01");
                        json!({"trend": {"points": [point]}, "period_range": {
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
                    state.frappe_boot = Some(json!({"user": {"can_read": [invoice, "GL Entry"]}}));
                    let (companies, overview) = load(state.erp_client.as_ref().unwrap(), doctype, "PARTY", state.frappe_boot.as_ref());
                    let extras = state.desk_loads.form_extras.get_or_insert_with(Default::default);
                    extras.customer_companies = companies;
                    extras.party_overview = overview;
                }
                let change = |field: &str, value: &str| fixture.app.invoke_frappe_party_overview_changed(field.into(), value.into());
                let snapshot = || current(&fixture.state.borrow());
                let panel = || fixture.app.get_frappe_form_panels().iter()
                    .find(|panel| panel.kind == "party-overview").unwrap().party_overview;
                change("company", "West");
                events.until("company data", || snapshot().sales["trend"].is_object()
                    && snapshot().balances["outstanding"].is_object() && snapshot().recent.is_array());
                assert_eq!(panel().company, "West");
                change("period", "This Quarter");
                events.until("period data", || snapshot().sales["trend"].is_object());
                assert_eq!(panel().period, "This Quarter");
                assert_eq!(panel().charts.row_data(0).unwrap().labels.row_data(0).unwrap(), "Sep 2026");
                assert_eq!(snapshot().balances["outstanding"]["value"], 20);
                change("doc_type", order);
                events.until("type data", || snapshot().recent[0]["name"] == order);
                assert_eq!(panel().recent.row_data(0).unwrap().name, order);

                let requests = server.requests.lock().unwrap();
                let payloads = |suffix: &str| requests.iter().filter(|request| request.route.ends_with(suffix))
                    .map(|request| serde_json::from_str::<Value>(&request.body).unwrap()).collect::<Vec<_>>();
                assert_eq!(payloads(&format!("get_{key}_companies")), [json!({(key): "PARTY"})]);
                assert_eq!(payloads(&format!("get_{key}_overview")), [
                    json!({(key): "PARTY", "company": "East", "period": "Current Fiscal Year"}),
                    json!({(key): "PARTY", "company": "West", "period": "Current Fiscal Year"}),
                    json!({(key): "PARTY", "company": "West", "period": "This Quarter"}),
                ]);
                assert_eq!(payloads(&format!("get_{key}_{balance}")), [
                    json!({(key): "PARTY", "company": "East"}), json!({(key): "PARTY", "company": "West"}),
                ]);
                assert_eq!(payloads(&format!("get_{key}_transactions")), [
                    json!({(key): "PARTY", "company": "East", "doc_type": "All", "limit": 10}),
                    json!({(key): "PARTY", "company": "West", "doc_type": "All", "limit": 10}),
                    json!({(key): "PARTY", "company": "West", "doc_type": order, "limit": 10}),
                ]);
            }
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
                        json!({"currency":"USD","position":{(metric):{"value":300}},
                            "period_range":{"from_date":"2026-01-01","to_date":"2026-12-31"}})
                    } else if request.route.ends_with("_transactions") {
                        assert_eq!(args["doc_type"], "All");
                        assert_eq!(args["limit"], 10);
                        json!([])
                    } else {
                        assert!(request.route.ends_with("_receivables") || request.route.ends_with("_payables"));
                        assert_eq!(args.as_object().unwrap().len(), 2);
                        json!({"currency":"USD", "outstanding":{"value":200}, "overdue":{"value":0}, "advances":{"value":25}})
                    }
                };
                DeskReply::json(json!({"message":message}))
            });
            let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
            let boot = json!({"user":{"can_read":[invoice,"GL Entry"],"defaults":{"company":["ACME"]}}});
            let (_, overview) = load(&client, doctype, "PARTY", Some(&boot));
            let overview = overview.unwrap();
            let party = PartyOverview::for_doctype(doctype).unwrap();
            assert_eq!(overview.cards(doctype, Some(&boot)).len(), 4);
            assert_eq!(overview.cards(doctype, Some(&boot))[0], (format!("{} USD 300", party.net_label), report));
            let filters = overview.filters(&party, "PARTY", report).unwrap();
            assert_eq!(Value::Object(filters), json!({"tree_type":doctype,"entity":["PARTY"],"doc_type":invoice,
                "company":"ACME","from_date":"2026-01-01","to_date":"2026-12-31","value_quantity":"Value"}));
        }
    }

    #[test]
    fn party_overview_shortcut_loads_unreconciled_entries_for_the_selected_party() {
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
                let (_, overview) = load(state.erp_client.as_ref().unwrap(), "Customer", "Cust-A", state.frappe_boot.as_ref());
                let overview = overview.unwrap();
                assert_eq!(overview.cards("Customer", state.frappe_boot.as_ref()).last().unwrap().1, RECONCILIATION);
                assert_eq!(overview.cards("Customer", None).last().unwrap().1, "Accounts Receivable");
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
