use super::*;
use serde_json::{Value, json};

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
    sales: Value,
    balances: Value,
}

pub(in crate::frappe_core) fn load(
    client: &ErpClient, doctype: &str, name: &str, boot: Option<&Value>,
) -> (Option<Value>, Option<Overview>) {
    let Some(party) = PartyOverview::for_doctype(doctype) else { return (None, None) };
    let mut args = json!({(party.key): name});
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
    args["company"] = json!(company);
    let accounts = [party.invoice, "GL Entry"].iter()
        .all(|doctype| frappe_boot_user_can(boot, "can_read", doctype));
    let sales_args = json!({(party.key): name, "company": company, "period": "Current Fiscal Year"});
    let sales = client.post_method(&endpoint(&format!("get_{}_overview", party.key)), &sales_args)
        .unwrap_or(Value::Null);
    let balances = if accounts {
        client.post_method(&endpoint(party.balance), &args).unwrap_or(Value::Null)
    } else { Value::Null };
    let sales = if accounts { sales } else { Value::Null };
    let overview = Overview { company: company.into(), sales, balances };
    (companies, Some(overview))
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
