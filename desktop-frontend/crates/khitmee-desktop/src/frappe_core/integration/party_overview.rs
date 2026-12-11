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
    pub(in crate::frappe_core) fn cards(&self, doctype: &str) -> Vec<(String, &'static str)> {
        let Some(party) = PartyOverview::for_doctype(doctype) else { return Vec::new() };
        [
            (party.net_label, &self.sales["position"][party.net], party.analytics, &self.sales),
            (party.balance_label, &self.balances["outstanding"], party.ledger, &self.balances),
            ("Overdue", &self.balances["overdue"], party.ledger, &self.balances),
            (party.advances_label, &self.balances["advances"], party.ledger, &self.balances),
        ].into_iter().filter_map(|(label, card, report, source)| {
            let value = crate::frappe_report::format::value_as_f64(card.get("value")?)?;
            let currency = source["currency"].as_str().unwrap_or_default();
            Some((format!("{label} {currency} {value:.0}"), report))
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

pub(super) fn navigate(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, report: &str) {
    let doctype = active_frappe_doctype(state);
    let Some(party) = PartyOverview::for_doctype(doctype) else { return };
    let Some(overview) = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.party_overview.as_ref())
    else { return };
    if overview.cards(doctype).iter().any(|(_, target)| *target == report) {
        if let Some(filters) = overview.filters(&party, &state.frappe_current_document, report) {
            open_report_async(app, state, desk, report, ReportEntry::Query, filters);
        }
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
            assert_eq!(overview.cards(doctype).len(), 4);
            assert_eq!(overview.cards(doctype)[0], (format!("{} USD 300", party.net_label), report));
            let filters = overview.filters(&party, "PARTY", report).unwrap();
            assert_eq!(Value::Object(filters), json!({"tree_type":doctype,"entity":["PARTY"],"doc_type":invoice,
                "company":"ACME","from_date":"2026-01-01","to_date":"2026-12-31","value_quantity":"Value"}));
        }
    }
}
