use khitmee_erp::write_path::value_is_truthy;
use serde_json::{json, Value};

mod accounts;
mod masters;
mod stock;
mod transaction_links;
pub(super) use stock::item_sale_purchase_flags;

struct Context<'a> {
    doc: &'a Value,
    row: &'a Value,
    boot: &'a Value,
    field: &'a str,
    target: &'a str,
    fields: &'a [Value],
    parent_fields: &'a [Value],
}

impl Context<'_> {
    fn company(&self) -> &Value {
        let company = self.doc.get("company").or_else(|| self.row.get("company"));
        self.boot["docs"].as_array().into_iter().flatten()
            .find(|doc| doc["doctype"] == ":Company" && doc.get("name") == company)
            .unwrap_or(&Value::Null)
    }
}

pub(super) struct LinkWarning {
    pub field: &'static str,
    pub message: String,
}

enum Query {
    Search(Option<&'static str>, Value, Option<LinkWarning>),
    Blocked(&'static str),
}

fn filtered(filters: Value) -> Query {
    Query::Search(None, filters, None)
}

fn custom(method: &'static str, filters: Value) -> Query {
    Query::Search(Some(method), filters, None)
}

struct Rule {
    doctypes: &'static [&'static str],
    table: &'static str,
    field: &'static str,
    resolve: fn(&Context<'_>) -> Query,
}

const fn rule(
    doctypes: &'static [&'static str],
    table: &'static str,
    field: &'static str,
    resolve: fn(&Context<'_>) -> Query,
) -> Rule {
    Rule { doctypes, table, field, resolve }
}

impl Rule {
    fn matches(&self, doctype: &str, table: &str, field: &str, target: &str) -> bool {
        self.doctypes.contains(&doctype)
            && (self.table == table || self.table == "*")
            && (self.field == field || self.field == "Link:Warehouse" && target == "Warehouse")
    }
}

const SELLING: &[&str] = &["Quotation", "Sales Order", "Delivery Note", "Sales Invoice", "POS Invoice"];
const BUYING: &[&str] = &[
    "Request for Quotation", "Supplier Quotation", "Purchase Order", "Purchase Receipt",
    "Purchase Invoice",
];
const CONTROLLER_QUERIES: &[Rule] = &[
    rule(&[super::payment_reconciliation::DOCTYPE], "", "party_type", |c| {
        let types: Vec<_> = c.boot["party_account_types"].as_object().into_iter().flat_map(|types| types.keys()).collect();
        filtered(json!({"name": ["in", types]}))
    }),
    rule(&[super::payment_reconciliation::DOCTYPE], "", "receivable_payable_account", |c| {
        let party_type = string(&c.doc["party_type"]);
        let (account, root) = match party_type {
            "Employee" => (json!(["in", ["Receivable", "Payable"]]), json!(["in", ["Asset", "Liability"]])),
            "Customer" => (c.boot["party_account_types"][party_type].clone(), json!("Asset")),
            _ => (c.boot["party_account_types"][party_type].clone(), json!("Liability")),
        };
        filtered(json!({"company": c.doc["company"], "is_group": 0, "account_type": account, "root_type": root}))
    }),
    rule(&[super::payment_reconciliation::DOCTYPE], "", "default_advance_account", |c| {
        let (account, root) = if c.doc["party_type"] == "Customer" { ("Receivable", "Liability") } else { ("Payable", "Asset") };
        filtered(json!({"company": c.doc["company"], "is_group": 0, "account_type": account, "root_type": root}))
    }),
    rule(&[super::payment_reconciliation::DOCTYPE], "", "bank_cash_account", |c| filtered(json!([
        ["Account", "company", "=", c.doc["company"]], ["Account", "is_group", "=", 0],
        ["Account", "account_type", "in", ["Bank", "Cash"]],
    ]))),
    rule(&[super::payment_reconciliation::DOCTYPE], "", "cost_center", company_leaf),
    rule(&[super::payment_reconciliation::DOCTYPE], "payments", "cost_center", company_leaf),
    rule(&[super::payment_reconciliation::DOCTYPE], "allocation", "cost_center", company_leaf),
    rule(&["Item"], "", "item_group", |_| filtered(json!({"is_group":0}))),
    rule(&["Customer"], "", "customer_primary_address", customer_primary),
    rule(&["Customer"], "", "customer_primary_contact", customer_primary),
    rule(&["Supplier"], "", "supplier_primary_address", supplier_primary),
    rule(&["Supplier"], "", "supplier_primary_contact", supplier_primary),
    rule(&["POS Invoice"], "items", "item_code", |c| custom(
        "erpnext.accounts.doctype.pos_invoice.pos_invoice.item_query",
        json!({"has_variants":["=",0],"is_sales_item":["=",1],"disabled":["=",0],
            "is_fixed_asset":["=",0],"pos_profile":["=",c.doc.get("pos_profile")]}),
    )),
    rule(SELLING, "items", "item_code", selling_item),
    rule(BUYING, "items", "item_code", buying_item),
    rule(SELLING, "", "customer", |c| party(c.doc)),
    rule(BUYING, "", "supplier", |c| party(c.doc)),
    rule(&["Request for Quotation"], "suppliers", "supplier", |c| party(c.doc)),
    rule(&["Sales Invoice", "Delivery Note", "Sales Order"], "items", "warehouse", item_warehouse),
    rule(&["Quotation", "Supplier Quotation", "Request for Quotation"], "items", "warehouse", company_leaf),
    rule(&["POS Invoice"], "", "set_warehouse", |c| filtered(json!({"company": string(&c.doc["company"])}))),
    rule(&["Sales Invoice", "Delivery Note", "Sales Order", "Purchase Order", "Purchase Receipt",
        "Purchase Invoice", "POS Profile", "Stock Reconciliation", "Stock Entry",
        "Landed Cost Voucher", "Asset Capitalization"], "*", "Link:Warehouse", |c| {
        filtered(warehouse_filters(c.doc))
    }),
];

const ITEM_QUERY: &str = "erpnext.controllers.queries.item_query";

fn customer_primary(c: &Context<'_>) -> Query {
    custom("erpnext.selling.doctype.customer.customer.get_customer_primary",
        json!({"customer": c.doc["name"], "type": c.target}))
}

fn supplier_primary(c: &Context<'_>) -> Query {
    custom("erpnext.buying.doctype.supplier.supplier.get_supplier_primary",
        json!({"supplier": c.doc["name"], "type": c.target}))
}

fn selling_item(c: &Context<'_>) -> Query {
    let customer = if c.doc["doctype"] == "Quotation" && c.doc["quotation_to"] == "Customer" {
        &c.doc["party_name"]
    } else {
        &c.doc["customer"]
    };
    custom(ITEM_QUERY, json!({
        "is_sales_item": 1, "customer": nonempty(customer), "has_variants": 0, "company": c.doc["company"]
    }))
}

fn buying_item(c: &Context<'_>) -> Query {
    let mut filters = json!({"supplier": c.doc["supplier"], "company": c.doc["company"]});
    if value_is_truthy(c.doc.get("is_subcontracted")) {
        if value_is_truthy(c.doc.get("is_old_subcontracting_flow")) {
            filters["is_sub_contracted_item"] = json!(1);
        } else {
            filters["is_stock_item"] = json!(0);
        }
    } else {
        filters["is_purchase_item"] = json!(1);
        filters["has_variants"] = json!(0);
    }
    custom(ITEM_QUERY, filters)
}

fn party(doc: &Value) -> Query {
    custom("erpnext.controllers.queries.party_query", json!({"disabled": 0, "company": doc["company"]}))
}

fn company_leaf(c: &Context<'_>) -> Query {
    filtered(json!({"company": c.doc["company"], "is_group": 0}))
}

fn warehouse_filters(doc: &Value) -> Value {
    json!([["Warehouse", "company", "in", ["", string(&doc["company"])]], ["Warehouse", "is_group", "=", 0]])
}

fn item_warehouse(c: &Context<'_>) -> Query {
    let mut filters = warehouse_filters(c.doc);
    if let Some(item) = nonempty(&c.row["item_code"]) {
        filters.as_array_mut().unwrap().push(json!(["Bin", "item_code", "=", item]));
        custom("erpnext.controllers.queries.warehouse_query", filters)
    } else {
        filtered(filters)
    }
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub(super) struct FormLink<'a> {
    pub doc: &'a Value,
    pub row: &'a Value,
    pub boot: &'a Value,
    pub doctype: &'a str,
    pub table: &'a str,
    pub reference: &'a str,
    pub field: &'a str,
    pub target: &'a str,
    pub parent_fields: &'a [Value],
    pub fields: &'a [Value],
    pub ignore_user_permissions: Option<&'a Value>,
}

impl FormLink<'_> {
    #[cfg(test)]
    pub fn request(&self, text: &str) -> Result<Value, &'static str> {
        self.request_with_feedback(text).map(|(request, _)| request)
    }

    pub fn request_with_feedback(&self, text: &str) -> Result<(Value, Option<LinkWarning>), &'static str> {
        let context = Context {
            doc: self.doc, row: self.row, boot: self.boot, field: self.field,
            target: self.target, fields: self.fields, parent_fields: self.parent_fields,
        };
        let rule = accounts::RULES.iter().chain(masters::RULES).chain(stock::RULES)
            .chain(transaction_links::RULES).chain(CONTROLLER_QUERIES)
            .find(|rule| rule.matches(self.doctype, self.table, self.field, self.target));
        let mut request = json!({
            "txt": text, "doctype": self.target, "reference_doctype": self.reference,
            "link_fieldname": self.field,
            "page_length": self.boot["sysdefaults"]["link_field_results_limit"].as_i64()
                .or_else(|| string(&self.boot["sysdefaults"]["link_field_results_limit"]).parse().ok())
                .filter(|limit| *limit != 0).unwrap_or(10),
        });
        if let Some(ignore) = self.ignore_user_permissions {
            request["ignore_user_permissions"] = ignore.clone();
        }
        let mut warning = None;
        if let Some(rule) = rule {
            let (method, mut filters, feedback) = match (rule.resolve)(&context) {
                Query::Search(method, filters, feedback) => (method, filters, feedback),
                Query::Blocked(message) => return Err(message),
            };
            warning = feedback;
            if let Some(method) = method {
                request["query"] = json!(method);
            }
            if let Some(filters) = filters.as_object_mut() {
                filters.retain(|key, value| !value.is_null() && (js_truthy(value)
                    || !self.parent_fields.iter().any(|field| field["fieldname"] == *key
                        && matches!(field["fieldtype"].as_str(), Some("Link" | "Dynamic Link")))));
            }
            if !filters.is_null() {
                request["filters"] = filters;
            }
        }
        Ok((request, warning))
    }

    pub fn set_dimension_query(&self, request: &mut Value) {
        let context = Context {
            doc: self.doc, row: self.row, boot: self.boot, field: self.field,
            target: self.target, fields: self.fields, parent_fields: self.parent_fields,
        };
        if let Query::Search(Some(method), filters, _) = accounts::cost_center(&context) {
            request["query"] = method.into();
            request["filters"] = filters;
        }
    }

    pub fn lookup(&self) -> Option<stock::Lookup> {
        stock::Lookup::for_form(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use crate::frappe_core::router::Route;

    pub(super) fn assert_query(
        doc: Value, row: Value, table: &str, field: &str, target: &str,
        boot: Value, query: Option<&str>, filters: Value,
    ) {
        let doctype = doc["doctype"].as_str().unwrap();
        let reference = if table.is_empty() {
            doctype
        } else {
            row["doctype"].as_str().unwrap_or("Child")
        };
        let mut expected = json!({
            "txt":"probe","doctype":target,"reference_doctype":reference,"page_length":15,
            "link_fieldname":field,"ignore_user_permissions":0,
        });
        if let Some(query) = query { expected["query"] = json!(query); }
        if !filters.is_null() { expected["filters"] = filters; }
        let request = FormLink {
            doc: &doc, row: &row, boot: &boot, doctype, table, reference, field, target,
            parent_fields: &[], fields: &[], ignore_user_permissions: Some(&json!(0)),
        }.request("probe").unwrap();
        assert_eq!(request, expected, "{doctype}.{table}.{field}");
    }

    #[test]
    fn populated_link_filters_survive_and_empty_link_filters_are_dropped() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":"15"}});
        let parent_fields = [
            json!({"fieldname":"company","fieldtype":"Link","options":"Company"}),
            json!({"fieldname":"customer","fieldtype":"Link","options":"Customer"}),
        ];
        let doc = json!({"doctype":"Sales Invoice","company":"Co","customer":"Buyer Ltd"});
        let request = FormLink {
            doc: &doc, row: &Value::Null, boot: &boot, doctype: "Sales Invoice", table: "items",
            reference: "Sales Invoice Item", field: "item_code", target: "Item",
            parent_fields: &parent_fields, fields: &[], ignore_user_permissions: None,
        }.request("probe").unwrap();
        assert_eq!(request["filters"],
            json!({"is_sales_item":1,"has_variants":0,"company":"Co","customer":"Buyer Ltd"}));

        let doc = json!({"doctype":"Sales Invoice","company":"Co","customer":""});
        let request = FormLink {
            doc: &doc, row: &Value::Null, boot: &boot, doctype: "Sales Invoice", table: "items",
            reference: "Sales Invoice Item", field: "item_code", target: "Item",
            parent_fields: &parent_fields, fields: &[], ignore_user_permissions: None,
        }.request("probe").unwrap();
        assert_eq!(request["filters"], json!({"is_sales_item":1,"has_variants":0,"company":"Co"}));
    }

    #[test]
    fn transaction_controller_requests_match_desk() {
        let boot = json!({"sysdefaults":{"link_field_results_limit":"15"}});
        for (doctype, table, field, target, doc, row, query, filters) in [
            ("Sales Invoice", "items", "item_code", "Item", json!({"customer":"Buyer"}), Value::Null,
                Some(ITEM_QUERY), json!({"is_sales_item":1,"has_variants":0,"company":"Co","customer":"Buyer"})),
            ("Quotation", "items", "item_code", "Item", json!({"quotation_to":"Customer","party_name":"Buyer"}), Value::Null,
                Some(ITEM_QUERY), json!({"is_sales_item":1,"has_variants":0,"company":"Co","customer":"Buyer"})),
            ("POS Invoice", "items", "item_code", "Item", json!({"pos_profile":"Profile"}), Value::Null,
                Some("erpnext.accounts.doctype.pos_invoice.pos_invoice.item_query"),
                json!({"has_variants":["=",0],"is_sales_item":["=",1],"disabled":["=",0],"is_fixed_asset":["=",0],"pos_profile":["=","Profile"]})),
            ("Purchase Invoice", "items", "item_code", "Item", json!({"supplier":"Vendor"}), Value::Null,
                Some(ITEM_QUERY), json!({"is_purchase_item":1,"has_variants":0,"company":"Co","supplier":"Vendor"})),
            ("Purchase Order", "items", "item_code", "Item", json!({"is_subcontracted":1}), Value::Null,
                Some(ITEM_QUERY), json!({"is_stock_item":0,"company":"Co"})),
            ("Purchase Receipt", "items", "item_code", "Item", json!({"is_subcontracted":1,"is_old_subcontracting_flow":1}), Value::Null,
                Some(ITEM_QUERY), json!({"is_sub_contracted_item":1,"company":"Co"})),
            ("Sales Invoice", "", "customer", "Customer", json!({}), Value::Null,
                Some("erpnext.controllers.queries.party_query"), json!({"disabled":0,"company":"Co"})),
            ("Purchase Order", "", "supplier", "Supplier", json!({}), Value::Null,
                Some("erpnext.controllers.queries.party_query"), json!({"disabled":0,"company":"Co"})),
            ("Request for Quotation", "suppliers", "supplier", "Supplier", json!({}), Value::Null,
                Some("erpnext.controllers.queries.party_query"), json!({"disabled":0,"company":"Co"})),
            ("Sales Order", "items", "warehouse", "Warehouse", json!({}), json!({"item_code":"SKU"}),
                Some("erpnext.controllers.queries.warehouse_query"),
                json!([["Warehouse","company","in",["","Co"]],["Warehouse","is_group","=",0],["Bin","item_code","=","SKU"]])),
            ("Sales Invoice", "items", "warehouse", "Warehouse", json!({}), json!({}), None,
                json!([["Warehouse","company","in",["","Co"]],["Warehouse","is_group","=",0]])),
            ("Purchase Receipt", "", "set_warehouse", "Warehouse", json!({}), Value::Null, None,
                json!([["Warehouse","company","in",["","Co"]],["Warehouse","is_group","=",0]])),
            ("Quotation", "items", "warehouse", "Warehouse", json!({}), Value::Null, None,
                json!({"company":"Co","is_group":0})),
            ("Item", "", "item_group", "Item Group", json!({}), Value::Null, None, json!({"is_group":0})),
            ("POS Invoice", "", "set_warehouse", "Warehouse", json!({}), Value::Null, None, json!({"company":"Co"})),
            ("Payment Entry", "", "custom_warehouse", "Warehouse", json!({}), Value::Null, None, Value::Null),
        ] {
            let mut doc = doc;
            doc["doctype"] = json!(doctype);
            doc["company"] = json!("Co");
            assert_query(doc, row, table, field, target, boot.clone(), query, filters);
        }
    }

    #[test]
    fn inline_grid_link_uses_the_selected_rows_query_and_updates_only_that_row() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":[{"value":"Stores","description":""}]})));
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Sales Order".into(), name: "SO-1".into(),
            });
            fixture.app.set_frappe_show_primary_action(true);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Sales Order".into();
                state.frappe_current_document = "SO-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Sales Order","name":"SO-1","company":"Co","items":[
                        {"name":"line-1","item_code":"SKU-1","warehouse":"Other"},
                        {"name":"line-2","item_code":"SKU-2","warehouse":"Previous"},
                    ],
                }));
                state.frappe_metadata.insert("Sales Order".into(), json!({"docs":[
                    {"name":"Sales Order","doctype":"DocType","fields":[
                        {"fieldname":"items","fieldtype":"Table","options":"Sales Order Item"},
                    ]},
                    {"name":"Sales Order Item","doctype":"DocType","fields":[
                        {"fieldname":"warehouse","fieldtype":"Link","options":"Warehouse","ignore_user_permissions":0},
                    ]},
                ]}));
            }
            fixture.app.invoke_frappe_grid_link_search("items".into(), 1, "warehouse".into());
            assert_eq!(fixture.app.get_link_popup_query().as_str(), "Previous");
            fixture.app.invoke_link_popup_query_edited("Sto".into());
            std::thread::sleep(std::time::Duration::from_millis(500));
            slint::platform::update_timers_and_animations();
            events.until("warehouse search result", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
            {
                let requests = server.requests.lock().unwrap();
                let searches: Vec<_> = requests.iter().filter(|request| {
                    request.route == "POST /api/method/frappe.desk.search.search_link"
                }).collect();
                assert_eq!(searches.len(), 1);
                assert_eq!(searches[0].body, concat!(
                    "doctype=Warehouse&filters=%5B%5B%22Warehouse%22%2C%22company%22%2C%22in%22%2C%5B%22%22%2C%22Co%22%5D%5D",
                    "%2C%5B%22Warehouse%22%2C%22is_group%22%2C%22%3D%22%2C0%5D",
                    "%2C%5B%22Bin%22%2C%22item_code%22%2C%22%3D%22%2C%22SKU-2%22%5D%5D",
                    "&ignore_user_permissions=0&link_fieldname=warehouse&page_length=10",
                    "&query=erpnext.controllers.queries.warehouse_query&reference_doctype=Sales+Order+Item&txt=Sto",
                ));
            }
            fixture.app.invoke_link_popup_option_selected("Stores".into());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["items"][0]["warehouse"], "Other");
            assert_eq!(doc["items"][1]["warehouse"], "Stores");
            assert!(state.frappe_form_dirty);
        });
    }

    #[test]
    fn sales_invoice_link_popup_sends_form_search() {
        run_ui(|events| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":[{"value":"Buyer","description":""}]})));
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Sales Invoice".into(), name: "INV-1".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Sales Invoice".to_owned();
                state.frappe_current_document_payload = Some(json!({"doctype":"Sales Invoice","company":"Co"}));
                state.frappe_metadata.insert("Sales Invoice".into(), json!({"fields": [
                    {"fieldname":"customer","fieldtype":"Link","options":"Customer","ignore_user_permissions":0},
                ]}));
            }
            fixture.app.invoke_frappe_link_search("customer".into(), "Customer".into(), "Customer".into(), "Buy".into());
            std::thread::sleep(std::time::Duration::from_millis(500));
            slint::platform::update_timers_and_animations();
            events.until("customer search result", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
            let requests = server.requests.lock().unwrap();
            let requests: Vec<_> = requests.iter().filter(|request| {
                request.route.contains("/api/method/frappe.desk.search.search_link")
            }).collect();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].route, "POST /api/method/frappe.desk.search.search_link");
            assert_eq!(requests[0].body, concat!(
                "doctype=Customer&filters=%7B%22company%22%3A%22Co%22%2C%22disabled%22%3A0%7D",
                "&ignore_user_permissions=0&link_fieldname=customer&page_length=10",
                "&query=erpnext.controllers.queries.party_query&reference_doctype=Sales+Invoice&txt=Buy",
            ));
        });
    }
}
