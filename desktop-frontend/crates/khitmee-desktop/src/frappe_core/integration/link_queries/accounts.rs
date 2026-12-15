use super::*;

const PAYMENT: &[&str] = &["Payment Entry"];
const JOURNAL: &[&str] = &["Journal Entry"];
const REVALUATION: &[&str] = &["Exchange Rate Revaluation"];
const PARTIES: &[&str] = &["Customer", "Supplier"];
const SALES_TAX_FORMS: &[&str] = &[
    "Sales Order", "Delivery Note", "Sales Invoice", "Sales Taxes and Charges Template",
];
const PURCHASE_TAX_FORMS: &[&str] = &[
    "Purchase Order", "Purchase Receipt", "Purchase Invoice",
    "Purchase Taxes and Charges Template", "Payment Entry",
];
const COST_CENTER_FORMS: &[&str] = &[
    "Quotation", "Sales Order", "Delivery Note", "Sales Invoice", "POS Invoice",
    "Request for Quotation", "Supplier Quotation", "Purchase Order", "Purchase Receipt",
    "Purchase Invoice", "Material Request", "Stock Entry", "Stock Reconciliation",
    "Payment Entry", "Journal Entry",
];
const PROJECT_QUERY: &str = "erpnext.controllers.queries.get_project_name";
const COST_CENTER_QUERY: &str = "erpnext.controllers.queries.get_filtered_dimensions";

pub(super) const RULES: &[Rule] = &[
    rule(SALES_TAX_FORMS, "taxes", "account_head", |c| {
        tax_account(c, &["Tax", "Chargeable", "Expense Account"])
    }),
    rule(PURCHASE_TAX_FORMS, "taxes", "account_head", |c| {
        tax_account(c, &["Tax", "Chargeable", "Income Account", "Expenses Included In Valuation"])
    }),
    rule(SELLING, "items", "item_tax_template", item_tax_template),
    rule(BUYING, "items", "item_tax_template", item_tax_template),
    rule(&["Sales Invoice"], "", "debit_to", |c| invoice_account(c, "Receivable")),
    rule(&["Purchase Invoice"], "", "credit_to", |c| invoice_account(c, "Payable")),
    rule(PAYMENT, "", "paid_from", payment_account),
    rule(PAYMENT, "", "paid_to", payment_account),
    rule(PAYMENT, "", "party", payment_party),
    rule(PAYMENT, "", "party_type", |c| {
        if c.doc["company"].as_str().is_none_or(str::is_empty) {
            return Query::Blocked("Please select a Company first.");
        }
        let types: Vec<_> = c.boot["party_account_types"].as_object().into_iter().flat_map(|obj| obj.keys()).collect();
        filtered(json!({"name":["in",types]}))
    }),
    rule(PAYMENT, "references", "reference_doctype", payment_reference_type),
    rule(PAYMENT, "references", "reference_name", payment_reference),
    rule(PAYMENT, "deductions", "account", company_leaf),
    rule(JOURNAL, "", "periodic_entry_difference_account", company_leaf),
    rule(JOURNAL, "", "stock_asset_account", |c| filtered(
        json!({"company":c.doc["company"], "is_group":0, "account_type":"Stock"}),
    )),
    rule(JOURNAL, "accounts", "account", journal_account),
    rule(JOURNAL, "accounts", "party_type", |c| custom(
        "erpnext.setup.doctype.party_type.party_type.get_party_type", json!({"account":c.row["account"]}),
    )),
    rule(JOURNAL, "accounts", "reference_name", journal_reference),
    rule(REVALUATION, "accounts", "party_type", |c| {
        let types: Vec<_> = c.boot["party_account_types"].as_object().into_iter().flat_map(|obj| obj.keys()).collect();
        filtered(json!({"name":["in",types]}))
    }),
    rule(REVALUATION, "accounts", "account", |c| filtered(json!({"company":c.doc["company"]}))),
    rule(PARTIES, "accounts", "account", party_account),
    rule(PARTIES, "accounts", "advance_account", party_account),
    rule(&["Sales Invoice"], "items", "income_account", |c| custom(
        "erpnext.controllers.queries.get_income_account", json!({"company": c.doc["company"], "disabled": 0}),
    )),
    rule(&["Purchase Invoice", "Purchase Receipt"], "items", "expense_account", |c| custom(
        "erpnext.controllers.queries.get_expense_account", json!({"company": c.doc["company"], "disabled": 0}),
    )),
    rule(&["Sales Invoice", "POS Invoice"], "items", "expense_account", profit_loss_account),
    rule(&["Delivery Note"], "items", "expense_account", |c| {
        if value_is_truthy(c.company().get("enable_perpetual_inventory")) {
            profit_loss_account(c)
        } else {
            filtered(Value::Null)
        }
    }),
    rule(&["Purchase Order"], "items", "expense_account", |c| custom(
        "erpnext.controllers.queries.get_expense_account", json!({"company": c.doc["company"]}),
    )),
    rule(COST_CENTER_FORMS, "*", "cost_center", cost_center),
    rule(SELLING, "", "project", |c| project(c, &c.doc["customer"])),
    rule(PAYMENT, "", "project", |c| project(c, customer_party(c.doc))),
    rule(JOURNAL, "accounts", "project", |c| project(c, customer_party(c.row))),
    rule(BUYING, "", "project", |c| project(c, &Value::Null)),
    rule(BUYING, "items", "project", |c| project(c, &Value::Null)),
];

fn tax_account(c: &Context<'_>, account_types: &[&str]) -> Query {
    custom("erpnext.controllers.queries.tax_account_query",
        json!({"account_type":account_types,"company":c.doc["company"]}))
}

fn item_tax_template(c: &Context<'_>) -> Query {
    let company = nonempty(&c.doc["company"]);
    let Some(item_code) = nonempty(&c.row["item_code"]) else {
        return filtered(company.map_or(Value::Null, |company| json!({"company":company})));
    };
    let date = ["transaction_date", "bill_date"].iter()
        .map(|field| &c.doc[*field]).find(|value| js_truthy(value))
        .unwrap_or(&c.doc["posting_date"]);
    custom("erpnext.controllers.queries.get_tax_template", json!({
        "item_code": item_code,
        "valid_from": ["<=", date],
        "item_group": c.row["item_group"],
        "base_net_rate": c.row["base_net_rate"],
        "disabled": 0,
        "tax_category": nonempty(&c.doc["tax_category"]),
        "company": company,
    }))
}

fn invoice_account(c: &Context<'_>, account_type: &str) -> Query {
    filtered(json!({"account_type":account_type,"is_group":0,"company":c.doc["company"]}))
}

fn payment_account(c: &Context<'_>) -> Query {
    if nonempty(&c.doc["company"]).is_none() {
        return Query::Blocked("Please select a Company first.");
    }
    let payment_type = string(&c.doc["payment_type"]);
    let party_type = string(&c.doc["party_type"]);
    let (bank_direction, opposite_field) = if c.field == "paid_from" {
        ("Pay", "paid_to")
    } else {
        ("Receive", "paid_from")
    };
    let mut types = if payment_type == bank_direction || payment_type == "Internal Transfer" {
        vec![json!("Bank"), json!("Cash")]
    } else {
        vec![c.boot["party_account_types"][party_type].clone()]
    };
    if party_type == "Shareholder" {
        types.push(json!("Equity"));
    }
    let mut filters = json!({"account_type":["in",types],"is_group":0,"company":c.doc["company"]});
    if payment_type == "Internal Transfer" {
        if let Some(account) = nonempty(&c.doc[opposite_field]) {
            filters["name"] = json!(["!=", account]);
        }
    }
    filtered(filters)
}

fn payment_party(c: &Context<'_>) -> Query {
    match c.target {
        "Employee" => custom("erpnext.controllers.queries.employee_query", Value::Null),
        "Customer" | "Supplier" => party(c.doc),
        "Shareholder" => filtered(json!({"company":c.doc["company"]})),
        _ => filtered(Value::Null),
    }
}

fn payment_reference_type(c: &Context<'_>) -> Query {
    let doctypes: &[&str] = match c.doc["party_type"].as_str() {
        Some("Customer") => &["Sales Order", "Sales Invoice", "Journal Entry", "Dunning"],
        Some("Supplier") => &["Purchase Order", "Purchase Invoice", "Journal Entry"],
        _ => &["Journal Entry"],
    };
    filtered(json!({"name":["in",doctypes]}))
}

fn payment_reference(c: &Context<'_>) -> Query {
    let mut filters = json!({"docstatus":1,"company":c.doc["company"]});
    if matches!(c.target, "Sales Invoice" | "Sales Order" | "Purchase Invoice" | "Purchase Order" | "Dunning") {
        if let Some(party_type) = nonempty(&c.doc["party_type"]) {
            filters[party_type.to_lowercase()] = c.doc["party"].clone();
        }
    }
    filtered(filters)
}

fn journal_account(c: &Context<'_>) -> Query {
    filtered(super::super::journal_actions::account_filters(c.doc, &c.company()["default_currency"]))
}

fn journal_reference(c: &Context<'_>) -> Query {
    let target = c.target;
    let account = nonempty(&c.row["account"]);
    let party = nonempty(&c.row["party"]);
    if target == "Journal Entry" {
        return if let Some(account) = account {
            custom("erpnext.accounts.doctype.journal_entry.journal_entry.get_against_jv",
                json!({"account":account, "party":c.row["party"]}))
        } else {
            Query::Blocked("Please select an Account first.")
        };
    }
    let mut filters = vec![json!([target,"docstatus","=",1])];
    if matches!(target, "Sales Invoice" | "Purchase Invoice") {
        let Some(account) = account else { return Query::Blocked("Please select an Account first."); };
        filters.push(json!([target,"outstanding_amount","!=",0]));
        if let Some(cost_center) = nonempty(&c.row["cost_center"]) {
            filters.push(json!([target,"cost_center","in",["",cost_center]]));
        }
        let field = if target == "Sales Invoice" { "debit_to" } else { "credit_to" };
        filters.push(json!([target,field,"=",account]));
    }
    if matches!(target, "Sales Order" | "Purchase Order") {
        if party.is_none() || nonempty(&c.row["party_type"]).is_none() {
            return Query::Blocked("Please select a Party Type and Party first.");
        }
        filters.push(json!([target,"per_billed","<",100]));
    }
    if let Some(party) = party.filter(|_| nonempty(&c.row["party_type"]).is_some()) {
        if target.starts_with("Sales") {
            filters.push(json!([target,"customer","=",party]));
        } else if target.starts_with("Purchase") {
            filters.push(json!([target,"supplier","=",party]));
        }
    }
    filtered(json!(filters))
}

fn party_account(c: &Context<'_>) -> Query {
    let customer = c.doc["doctype"] == "Customer";
    let account_type = if customer { "Receivable" } else { "Payable" };
    let root_type = if customer == (c.field == "account") { "Asset" } else { "Liability" };
    let currency = nonempty(&c.doc["default_currency"])
        .or_else(|| nonempty(&c.company()["default_currency"]))
        .or_else(|| nonempty(&c.boot["sysdefaults"]["currency"]));
    let mut filters = json!({
        "account_type":account_type,"root_type":root_type,"company":c.row["company"],"is_group":0,
    });
    if c.field == "account" {
        filters["account_currency"] = json!(currency);
    }
    filtered(filters)
}

fn profit_loss_account(c: &Context<'_>) -> Query {
    filtered(json!({"company":c.doc["company"],"report_type":"Profit and Loss","is_group":0}))
}

pub(super) fn cost_center(c: &Context<'_>) -> Query {
    let source = if c.row.is_null() { c.doc } else { c.row };
    let account = c.fields.iter()
        .filter(|field| field["fieldtype"] == "Link" && field["options"] == "Account")
        .filter_map(|field| field["fieldname"].as_str().and_then(|key| nonempty(&source[key])))
        .next().unwrap_or_default();
    custom(COST_CENTER_QUERY, json!({"dimension":c.field,"account":account,"company":c.doc["company"]}))
}

fn customer_party(source: &Value) -> &Value {
    if source["party_type"] == "Customer" { &source["party"] } else { &Value::Null }
}

fn project(c: &Context<'_>, customer: &Value) -> Query {
    custom(PROJECT_QUERY, json!({"company":c.doc["company"],"customer":customer}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::assert_query;
    use super::super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use crate::frappe_core::router::Route;

    #[test]
    fn tax_account_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15}});
        let sales = json!(["Tax","Chargeable","Expense Account"]);
        let purchase = json!(["Tax","Chargeable","Income Account","Expenses Included In Valuation"]);
        for (doctype, child, types) in [
            ("Sales Order", "Sales Taxes and Charges", &sales),
            ("Sales Taxes and Charges Template", "Sales Taxes and Charges", &sales),
            ("Purchase Invoice", "Purchase Taxes and Charges", &purchase),
            ("Purchase Taxes and Charges Template", "Purchase Taxes and Charges", &purchase),
            ("Payment Entry", "Advance Taxes and Charges", &purchase),
        ] {
            assert_query(json!({"doctype":doctype,"company":"Co"}), json!({"doctype":child}),
                "taxes", "account_head", "Account", boot.clone(),
                Some("erpnext.controllers.queries.tax_account_query"),
                json!({"account_type":types,"company":"Co"}));
        }
        assert_query(json!({"doctype":"Quotation","company":"Co"}), json!({"doctype":"Sales Taxes and Charges"}),
            "taxes", "account_head", "Account", boot, None, Value::Null);
    }

    #[test]
    fn item_tax_template_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":15}});
        let doc = json!({"doctype":"Purchase Invoice","company":"Co","tax_category":"Export",
            "transaction_date":"2026-01-01","bill_date":"2026-02-01","posting_date":"2026-03-01"});
        let row = json!({"doctype":"Purchase Invoice Item","item_code":"SKU","item_group":"Parts","base_net_rate":0});
        for (transaction, bill, expected) in [
            ("2026-01-01", "2026-02-01", "2026-01-01"),
            ("", "2026-02-01", "2026-02-01"),
            ("", "", "2026-03-01"),
        ] {
            let mut doc = doc.clone();
            doc["transaction_date"] = json!(transaction);
            doc["bill_date"] = json!(bill);
            assert_query(doc, row.clone(), "items", "item_tax_template", "Item Tax Template", boot.clone(),
                Some("erpnext.controllers.queries.get_tax_template"), json!({
                    "item_code":"SKU","item_group":"Parts","base_net_rate":0,"valid_from":["<=",expected],
                    "disabled":0,"company":"Co","tax_category":"Export",
                }));
        }
        let row = json!({"doctype":"Sales Order Item"});
        assert_query(json!({"doctype":"Sales Order","company":"Co"}), row.clone(),
            "items", "item_tax_template", "Item Tax Template", boot.clone(), None, json!({"company":"Co"}));
        assert_query(json!({"doctype":"Sales Order"}), row,
            "items", "item_tax_template", "Item Tax Template", boot, None, Value::Null);
    }

    #[test]
    fn account_and_dimension_requests_match_desk() {
        let boot = json!({
            "sysdefaults":{"link_field_results_limit":15},
            "docs":[{"doctype":":Company","name":"Co","default_currency":"MMK","enable_perpetual_inventory":1}],
            "party_account_types":{"Customer":"Receivable","Supplier":"Payable","Shareholder":"Payable"},
        });
        let customer = json!({"party_type":"Customer","party":"Buyer","payment_type":"Receive"});
        for (doctype, table, field, target, doc, row, query, filters) in [
            ("Sales Invoice","","debit_to","Account",json!({}),Value::Null,None,json!({"account_type":"Receivable","is_group":0,"company":"Co"})),
            ("Purchase Invoice","","credit_to","Account",json!({}),Value::Null,None,json!({"account_type":"Payable","is_group":0,"company":"Co"})),
            ("Payment Entry","","paid_from","Account",customer.clone(),Value::Null,None,json!({"account_type":["in",["Receivable"]],"is_group":0,"company":"Co"})),
            ("Payment Entry","","paid_to","Account",customer.clone(),Value::Null,None,json!({"account_type":["in",["Bank","Cash"]],"is_group":0,"company":"Co"})),
            ("Payment Entry","","paid_to","Account",json!({"payment_type":"Pay","party_type":"Shareholder"}),Value::Null,None,json!({"account_type":["in",["Payable","Equity"]],"is_group":0,"company":"Co"})),
            ("Payment Entry","","paid_to","Account",json!({"payment_type":"Internal Transfer","paid_from":"Bank A"}),Value::Null,None,json!({"account_type":["in",["Bank","Cash"]],"is_group":0,"company":"Co","name":["!=","Bank A"]})),
            ("Payment Entry","","party","Customer",customer.clone(),Value::Null,Some("erpnext.controllers.queries.party_query"),json!({"disabled":0,"company":"Co"})),
            ("Payment Entry","","party","Employee",json!({"party_type":"Employee"}),Value::Null,Some("erpnext.controllers.queries.employee_query"),Value::Null),
            ("Payment Entry","","party","Shareholder",json!({"party_type":"Shareholder"}),Value::Null,None,json!({"company":"Co"})),
            ("Payment Entry","","party_type","Party Type",customer.clone(),Value::Null,None,json!({"name":["in",["Customer","Shareholder","Supplier"]]})),
            ("Payment Entry","references","reference_doctype","DocType",customer.clone(),json!({}),None,json!({"name":["in",["Sales Order","Sales Invoice","Journal Entry","Dunning"]]})),
            ("Payment Entry","references","reference_name","Sales Invoice",customer.clone(),json!({"reference_doctype":"Sales Invoice"}),None,json!({"docstatus":1,"company":"Co","customer":"Buyer"})),
            ("Payment Entry","references","reference_name","Journal Entry",customer.clone(),json!({"reference_doctype":"Journal Entry"}),None,json!({"docstatus":1,"company":"Co"})),
            ("Payment Entry","deductions","account","Account",json!({}),json!({}),None,json!({"is_group":0,"company":"Co"})),
            ("Journal Entry","accounts","account","Account",json!({"multi_currency":0}),json!({}),None,json!({"company":"Co","is_group":0,"account_currency":["in",["MMK",null]]})),
            ("Journal Entry","accounts","account","Account",json!({"multi_currency":1}),json!({}),None,json!({"company":"Co","is_group":0})),
            ("Journal Entry","accounts","party_type","Party Type",json!({}),json!({"account":"Debtors"}),Some("erpnext.setup.doctype.party_type.party_type.get_party_type"),json!({"account":"Debtors"})),
            ("Journal Entry","accounts","reference_name","Sales Invoice",json!({}),json!({"account":"Debtors","party_type":"Customer","party":"Buyer","cost_center":"Main"}),None,json!([["Sales Invoice","docstatus","=",1],["Sales Invoice","outstanding_amount","!=",0],["Sales Invoice","cost_center","in",["","Main"]],["Sales Invoice","debit_to","=","Debtors"],["Sales Invoice","customer","=","Buyer"]])),
            ("Journal Entry","accounts","reference_name","Purchase Order",json!({}),json!({"party_type":"Supplier","party":"Vendor"}),None,json!([["Purchase Order","docstatus","=",1],["Purchase Order","per_billed","<",100],["Purchase Order","supplier","=","Vendor"]])),
            ("Journal Entry","accounts","reference_name","Journal Entry",json!({}),json!({"account":"Debtors","party":"Buyer"}),Some("erpnext.accounts.doctype.journal_entry.journal_entry.get_against_jv"),json!({"account":"Debtors","party":"Buyer"})),
            ("Exchange Rate Revaluation","accounts","party_type","DocType",json!({}),json!({}),None,json!({"name":["in",["Customer","Shareholder","Supplier"]]})),
            ("Exchange Rate Revaluation","accounts","account","Account",json!({}),json!({}),None,json!({"company":"Co"})),
            ("Journal Entry","","periodic_entry_difference_account","Account",json!({}),Value::Null,None,json!({"is_group":0,"company":"Co"})),
            ("Journal Entry","","stock_asset_account","Account",json!({}),Value::Null,None,json!({"is_group":0,"company":"Co","account_type":"Stock"})),
            ("Customer","accounts","account","Account",json!({"default_currency":"EUR"}),json!({"company":"Holding"}),None,json!({"account_type":"Receivable","root_type":"Asset","company":"Holding","is_group":0,"account_currency":"EUR"})),
            ("Supplier","accounts","account","Account",json!({}),json!({"company":"Co"}),None,json!({"account_type":"Payable","root_type":"Liability","company":"Co","is_group":0,"account_currency":"MMK"})),
            ("Supplier","accounts","advance_account","Account",json!({}),json!({"company":"Co"}),None,json!({"account_type":"Payable","root_type":"Asset","company":"Co","is_group":0})),
            ("Customer","accounts","advance_account","Account",json!({"default_currency":"EUR"}),json!({"company":"Holding"}),None,json!({"account_type":"Receivable","root_type":"Liability","company":"Holding","is_group":0})),
            ("Sales Invoice","items","income_account","Account",json!({}),json!({}),Some("erpnext.controllers.queries.get_income_account"),json!({"company":"Co","disabled":0})),
            ("Purchase Invoice","items","expense_account","Account",json!({}),json!({}),Some("erpnext.controllers.queries.get_expense_account"),json!({"company":"Co","disabled":0})),
            ("Purchase Order","items","expense_account","Account",json!({}),json!({}),Some("erpnext.controllers.queries.get_expense_account"),json!({"company":"Co"})),
            ("Delivery Note","items","expense_account","Account",json!({}),json!({}),None,json!({"company":"Co","is_group":0,"report_type":"Profit and Loss"})),
            ("Sales Invoice","items","expense_account","Account",json!({}),json!({}),None,json!({"company":"Co","is_group":0,"report_type":"Profit and Loss"})),
            ("Payment Entry","deductions","cost_center","Cost Center",json!({}),json!({}),Some(COST_CENTER_QUERY),json!({"dimension":"cost_center","account":"","company":"Co"})),
            ("Sales Invoice","","project","Project",json!({"customer":"Buyer"}),Value::Null,Some(PROJECT_QUERY),json!({"company":"Co","customer":"Buyer"})),
            ("Payment Entry","","project","Project",customer.clone(),Value::Null,Some(PROJECT_QUERY),json!({"company":"Co","customer":"Buyer"})),
            ("Journal Entry","accounts","project","Project",json!({}),customer.clone(),Some(PROJECT_QUERY),json!({"company":"Co","customer":"Buyer"})),
            ("Purchase Receipt","items","project","Project",json!({}),json!({}),Some(PROJECT_QUERY),json!({"company":"Co"})),
            ("Purchase Order","","project","Project",json!({}),Value::Null,Some(PROJECT_QUERY),json!({"company":"Co"})),
        ] {
            let mut doc = doc;
            doc["doctype"] = json!(doctype);
            if !PARTIES.contains(&doctype) {
                doc["company"] = json!("Co");
            }
            assert_query(doc, row, table, field, target, boot.clone(), query, filters);
        }
    }

    #[test]
    fn cost_center_uses_first_populated_row_account_in_metadata_order() {
        let doc = json!({"company":"Co"});
        let row = json!({"expense_account":"","income_account":"Sales","account":"Other"});
        let fields = [
            json!({"fieldname":"expense_account","fieldtype":"Link","options":"Account"}),
            json!({"fieldname":"income_account","fieldtype":"Link","options":"Account"}),
            json!({"fieldname":"account","fieldtype":"Link","options":"Account"}),
        ];
        let request = FormLink {
            doc: &doc, row: &row, boot: &Value::Null, doctype: "Sales Invoice", table: "items",
            reference: "Sales Invoice Item", field: "cost_center", target: "Cost Center",
            parent_fields: &[], fields: &fields, ignore_user_permissions: None,
        }.request("Main").unwrap();
        assert_eq!(request["query"], COST_CENTER_QUERY);
        assert_eq!(request["filters"], json!({"dimension":"cost_center","account":"Sales","company":"Co"}));
    }

    #[test]
    fn payment_reference_popup_uses_the_edited_row_doctype() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":[{"value":"INV-1","description":""}]})));
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Payment Entry".into(), name: "PAY-1".into(),
            });
            let child = json!({"name":"Payment Entry Reference","fields":[
                {"fieldname":"reference_doctype","fieldtype":"Link","options":"DocType"},
                {"fieldname":"reference_name","fieldtype":"Dynamic Link","options":"reference_doctype"},
            ]});
            let doc = json!({"doctype":"Payment Entry","company":"Co","party_type":"Customer",
                "party":"Buyer","references":[{"reference_doctype":"Journal Entry"}]});
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Payment Entry".into();
                state.frappe_current_document_payload = Some(doc.clone());
                state.frappe_metadata.insert("Payment Entry".into(), json!({
                    "docs":[{"name":"Payment Entry","fields":[]},child.clone()],
                }));
            }
            fixture.desk.borrow_mut().write.open_child_row_modal(
                &doc, "references", "References", "Payment Entry Reference", 0, Some(&child), false, None,
            );
            fixture.app.invoke_child_modal_field_edited("reference_doctype".into(), "Sales Invoice".into());
            fixture.app.invoke_child_modal_link_search_requested("reference_name".into(), "reference_doctype".into());
            events.until("reference search result", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
            let requests = server.requests.lock().unwrap();
            let requests: Vec<_> = requests.iter().filter(|request| {
                request.route.contains("/api/method/frappe.desk.search.search_link")
            }).collect();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].route, concat!(
                "GET /api/method/frappe.desk.search.search_link?doctype=Sales+Invoice",
                "&filters=%7B%22company%22%3A%22Co%22%2C%22customer%22%3A%22Buyer%22%2C%22docstatus%22%3A1%7D",
                "&link_fieldname=reference_name&page_length=10&reference_doctype=Payment+Entry+Reference&txt=",
            ));
        });
    }
}
