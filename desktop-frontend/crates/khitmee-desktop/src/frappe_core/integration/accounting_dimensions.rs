use super::{super::form::FormExtras, ErpClient, frappe_fields};
use khitmee_erp::write_path::{extract_doctype_meta, value_is_truthy};
use serde_json::{json, Value};

pub(super) const GET_DIMENSIONS: &str = "erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions";

#[derive(Clone, PartialEq)]
pub(in crate::frappe_core) struct Dimensions {
    fields: Vec<Value>,
    defaults: Value,
    company: Option<Value>,
}

pub(in crate::frappe_core) fn load(client: &ErpClient, doctype: &str, metadata: &Value) -> Option<Dimensions> {
    if !super::super::transaction_defaults::supported(doctype)
        && !matches!(doctype, "Journal Entry" | "Material Request" | "Stock Reconciliation" | "POS Invoice" | "Asset Capitalization")
    {
        return None;
    }
    let metas = metadata["docs"].as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(metadata));
    if !metas.iter().flat_map(frappe_fields).any(|field| field["fieldtype"] == "Link"
        && value_is_truthy(field.get("is_custom_field"))
        && matches!(field["insert_after"].as_str(), Some("accounting_dimensions_section" | "dimension_col_break")))
    {
        return None;
    }
    let response = client.post_method(GET_DIMENSIONS, &json!({"with_cost_center_and_project": true})).ok()?;
    let fields = response[0].as_array()?.iter().filter(|field| field["document_type"] != "Project").cloned().collect();
    Some(Dimensions { fields, defaults: response[1].clone(), company: None })
}

impl Dimensions {
    pub(super) fn contains(&self, key: &str, target: &str) -> bool {
        self.fields.iter().any(|field| field["fieldname"] == key && field["document_type"] == target)
    }

    pub(in crate::frappe_core) fn update(&mut self, doc: &mut Value, metadata: &Value) {
        if !value_is_truthy(doc.get("__islocal")) || self.company.as_ref() == Some(&doc["company"]) {
            return;
        }
        let doctype = doc["doctype"].as_str().unwrap_or_default();
        let initial = self.company.replace(doc["company"].clone()).is_none();
        if !initial && !matches!(doctype, "Sales Invoice" | "Purchase Invoice" | "Purchase Order" | "Purchase Receipt"
            | "Delivery Note" | "Journal Entry" | "Payment Entry" | "Stock Entry" | "Stock Reconciliation"
            | "Material Request" | "POS Invoice" | "Asset Capitalization")
        {
            return;
        }
        let Some(defaults) = doc["company"].as_str().filter(|name| !name.is_empty()).and_then(|name| self.defaults.get(name)) else { return };
        let names = || self.fields.iter().filter_map(|field| field["fieldname"].as_str());
        if value_is_truthy(doc["__onload"].get("load_after_mapping")) && names().any(|key| value_is_truthy(doc.get(key))) {
            return;
        }
        let meta = extract_doctype_meta(metadata, doctype).unwrap_or_default();
        let table = if doc["items"].is_array() { "items" } else { "accounts" };
        for key in names().filter(|key| value_is_truthy(defaults.get(*key))) {
            if frappe_fields(&meta).iter().any(|field| field["fieldname"] == key) {
                doc[key] = defaults[key].clone();
            }
            for row in doc[table].as_array_mut().into_iter().flatten() {
                row[key] = defaults[key].clone();
            }
        }
    }
}

pub(super) fn copy_first_row(extras: Option<&FormExtras>, doc: &mut Value, table: &str, index: usize, meta: &Value) {
    let doctype = doc["doctype"].as_str().unwrap_or_default();
    let expected = match table {
        "accounts" if doctype == "Journal Entry" => "Journal Entry Account".to_owned(),
        "items" if super::super::transaction_defaults::supported(doctype) || matches!(doctype, "POS Invoice" | "Material Request") => format!("{doctype} Item"),
        "stock_items" if doctype == "Asset Capitalization" => "Asset Capitalization Stock Item".into(),
        "asset_items" if doctype == "Asset Capitalization" => "Asset Capitalization Asset Item".into(),
        "service_items" if doctype == "Asset Capitalization" => "Asset Capitalization Service Item".into(),
        _ => return,
    };
    if index == 0 || doc[table][index]["doctype"] != expected { return; }
    let dimensions = extras.and_then(|extras| extras.dimensions.as_ref());
    for field in frappe_fields(meta).iter().filter(|field| field["fieldtype"] == "Link") {
        let (Some(key), Some(target)) = (field["fieldname"].as_str(), field["options"].as_str()) else { continue };
        if key == "cost_center" || dimensions.is_some_and(|dimensions| dimensions.contains(key, target)) {
            if let Some(value) = doc[table][0].get(key).cloned() {
                doc[table][index][key] = value;
            } else if let Some(row) = doc[table][index].as_object_mut() {
                row.remove(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{desk_writes, desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer}};
    use crate::frappe_core::{form::refresh_frappe_form, router::Route};

    #[test]
    fn desktop_accounting_parity_accounting_dimensions_follow_company_and_first_row_and_filter_links() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let method = request.route.strip_prefix("POST /api/method/").unwrap_or_default();
                DeskReply::json(match method {
                    GET_DIMENSIONS => json!({"message": [[
                        {"fieldname":"region", "document_type":"Territory"},
                        {"fieldname":"project", "document_type":"Project"}
                    ], {"East":{"region":"East Office","project":"Unused"},"West":{"region":"West Office"}}]}),
                    "frappe.client.validate_link_and_fetch" => json!({"message":{"name":"West"}}),
                    "frappe.desk.search.search_link" => json!({"message":[{"value":"Sales West"}]}),
                    _ => json!({"message":{}}),
                })
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::NewForm { doctype: "Journal Entry".into() });
            let app = &fixture.app;
            let region = json!({"fieldname":"region", "label":"Region", "fieldtype":"Link", "options":"Territory",
                "insert_after":"dimension_col_break", "is_custom_field":1});
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Journal Entry".into();
                state.frappe_current_document.clear();
                state.frappe_form_dirty = true;
                state.frappe_metadata.insert("Journal Entry".into(), json!({"docs":[
                    {"doctype":"DocType","name":"Journal Entry","fields":[region,
                        {"fieldname":"company","fieldtype":"Link","options":"Company"},
                        {"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}]},
                    {"doctype":"DocType","name":"Journal Entry Account","fields":[region,
                        {"fieldname":"account","fieldtype":"Link","options":"Account"}]}
                ]}));
                state.frappe_current_document_payload = Some(json!({"doctype":"Journal Entry", "name":"new-journal-1", "__islocal":1,
                    "docstatus":0, "company":"East", "accounts":[{"doctype":"Journal Entry Account","account":"Sales"}]}));
                refresh_frappe_form(app, &mut state, "");
            }
            let doc = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            events.until("East dimensions", || doc()["region"] == "East Office");
            assert_eq!(doc()["accounts"][0]["region"], "East Office");
            assert!(doc().get("project").is_none());
            desk_writes::choose_form_link(app, &fixture.state.borrow(), &fixture.desk.borrow(), "company".into(), "Company".into(), "West".into());
            events.until("West dimensions", || doc()["region"] == "West Office");
            assert_eq!(doc()["accounts"][0]["region"], "West Office");
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["accounts"][0]["region"] = "Sales".into();
            app.set_frappe_show_primary_action(true);
            app.invoke_frappe_grid_add("accounts".into());
            assert_eq!(doc()["accounts"][1]["region"], "Sales");
            app.invoke_frappe_grid_link_search("accounts".into(), 0, "region".into());
            events.until_with_timers("dimension link results", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
            assert_eq!(fixture.desk.borrow().write.state.link_popup.options[0].value, "Sales West");
            let requests = server.requests.lock().unwrap();
            let setup: Vec<_> = requests.iter().filter(|request| request.route == format!("POST /api/method/{GET_DIMENSIONS}")).collect();
            assert_eq!(setup.len(), 1);
            assert_eq!(serde_json::from_str::<Value>(&setup[0].body).unwrap(), json!({"with_cost_center_and_project":true}));
            let search = requests.iter().find(|request| request.route == "POST /api/method/frappe.desk.search.search_link").unwrap();
            assert_eq!(search.body, concat!(
                "doctype=Territory&filters=%7B%22account%22%3A%22Sales%22%2C%22company%22%3A%22West%22%2C%22dimension%22%3A%22region%22%7D",
                "&link_fieldname=region&page_length=10&query=erpnext.controllers.queries.get_filtered_dimensions",
                "&reference_doctype=Journal+Entry+Account&txt=Sales",
            ));
        });
    }
}
