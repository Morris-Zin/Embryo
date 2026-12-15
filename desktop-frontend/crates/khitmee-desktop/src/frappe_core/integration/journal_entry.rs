use super::{friendly_message, ErpClient};
use crate::frappe_core::boot::frappe_company_currency;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionPrecision, TransactionSettings};
use khitmee_erp::views::retry_when_busy;
use serde_json::{json, Value};

#[cfg(test)]
#[path = "journal_entry_parity_tests.rs"]
mod parity_tests;

pub(super) fn handles(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == "Journal Entry" && table == "accounts"
        && matches!(field, "account" | "bank_account" | "debit_in_account_currency" | "credit_in_account_currency" | "exchange_rate" | "reference_name" | "party")
}

pub(in crate::frappe_core) fn payment_reference_error(doc: &Value) -> Option<String> {
    if doc["doctype"] != "Journal Entry" || number(&doc["docstatus"]) != 0.0 || truthy(&doc["is_system_generated"]) {
        return None;
    }
    let rows: Vec<String> = doc["accounts"].as_array()?.iter().enumerate()
        .filter(|(_, row)| row["reference_type"] == "Payment Entry")
        .map(|(position, row)| {
            let idx = number(&row["idx"]) as i64;
            format!("#{}", if idx > 0 { idx } else { position as i64 + 1 })
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    let list = match rows.len() {
        1 => rows[0].clone(),
        2 => format!("{} and {}", rows[0], rows[1]),
        _ => format!("{} and {}", rows[..rows.len() - 1].join(", "), rows[rows.len() - 1].as_str()),
    };
    Some(format!("Rows: {list} have 'Payment Entry' as reference_type. This should not be set manually."))
}

pub(in crate::frappe_core) fn refresh_draft(
    client: &ErpClient, doc: &mut Value, settings: &TransactionSettings<'_>,
) -> (bool, Option<String>) {
    if doc["doctype"] != "Journal Entry" || number(&doc["docstatus"]) != 0.0
        || truthy(&doc["__islocal"]) || !truthy(&doc["multi_currency"])
        || doc["voucher_type"] == "Exchange Gain Or Loss" || !truthy(&doc["company"])
    {
        return (false, None);
    }
    let previous = doc.clone();
    let mut error = None;
    let count = crate::frappe_write::child_table::child_row_count(doc, "accounts");
    for index in 0..count {
        if let Err(message) = edit_account(client, doc, index, "refresh", settings) {
            error.get_or_insert(message);
        }
    }
    let changed = (0..count).any(|index| ["debit", "credit"].into_iter().any(|field| {
        doc["accounts"][index][field].as_f64() != previous["accounts"][index][field].as_f64()
    }));
    (changed, error)
}

pub(super) fn edit_account(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    const ACCOUNT_DETAILS: &str =
        "erpnext.accounts.doctype.journal_entry.journal_entry.get_account_details_and_party_type";
    const EXCHANGE_RATE: &str =
        "erpnext.accounts.doctype.journal_entry.journal_entry.get_exchange_rate";
    if field == "reference_name" {
        return apply_outstanding(client, doc, index, settings);
    }
    if field == "party" {
        return apply_party_defaults(client, doc, index);
    }
    if field == "bank_account" {
        let row = &doc["accounts"][index];
        let mut account = Value::String(String::new());
        if let Some(bank_account) = row["bank_account"].as_str().filter(|name| !name.is_empty()) {
            let reference = "Journal Entry Account";
            let child = settings.metadata.and_then(|meta| super::frappe_root_meta(meta, reference));
            let fields = child.as_ref().map(super::frappe_fields).unwrap_or_default();
            let link = super::link_queries::FormLink {
                doc, row, doctype: "Journal Entry", table: "accounts", reference,
                field, target: "Bank Account", boot: settings.boot.unwrap_or(&Value::Null),
                parent_fields: &[], fields,
                ignore_user_permissions: fields.iter().find(|df| df["fieldname"] == field)
                    .and_then(|df| df.get("ignore_user_permissions")),
            };
            let (request, _) = link.request_with_feedback(bank_account)?;
            let result = client.validate_form_link(&request, &["account"])
                .map_err(|error| friendly_message(error.as_ref()))?;
            if !truthy(&result["name"]) {
                doc["accounts"][index]["bank_account"] = Value::Null;
            } else {
                account = result["account"].clone();
            }
        }
        doc["accounts"][index]["account"] = account;
        return edit_account(client, doc, index, "account", settings);
    }
    let row = &doc["accounts"][index];
    let currency = frappe_company_currency(settings.boot, doc).unwrap_or(&settings.defaults.default_currency);
    let domestic = !truthy(&doc["multi_currency"]) || row["account_currency"] == currency;
    let debit = number(&row["debit_in_account_currency"]);
    let credit = number(&row["credit_in_account_currency"]);
    let exchange_rate = number(&row["exchange_rate"]);

    match field {
        "account" if !truthy(&row["account"]) => {
            let row = &mut doc["accounts"][index];
            for name in ["party_type", "party", "bank_account"] {
                row[name] = Value::Null;
            }
            return Ok(());
        }
        "account" => {
            if !truthy(&doc["company"]) {
                return Err("Please select Company first".into());
            }
            if !truthy(&doc["posting_date"]) {
                return Err("Please select Posting Date first".into());
            }
            let mut args = json!({
                "account":row["account"], "date":doc["posting_date"], "company":doc["company"],
                "debit":debit, "credit":credit,
            });
            if let Some(rate) = row.get("exchange_rate") {
                args["exchange_rate"] = rate.clone();
            }
            let mut details = retry_when_busy(|| client.post_method(ACCOUNT_DETAILS, &args))
                .map_err(|error| friendly_message(error.as_ref()))?;
            let Some(fields) = details.as_object_mut().filter(|fields| !fields.is_empty()) else {
                return Ok(());
            };
            let rows = doc["accounts"].as_array_mut().unwrap();
            let difference = if index + 1 == rows.len() {
                rows[..index].iter().map(row_difference).sum()
            } else {
                0.0
            };
            let row = &mut rows[index];
            row.as_object_mut().unwrap().append(fields);
            fill_difference(row, difference);
        }
        _ if domestic => doc["accounts"][index]["exchange_rate"] = json!(1),
        "exchange_rate" => {}
        _ if matches!(exchange_rate, 0.0 | 1.0) || row["account_type"] == "Bank" => {
            let mut args = json!({
                "posting_date":doc["posting_date"], "account":row["account"],
                "account_currency":row["account_currency"], "company":doc["company"],
                "reference_type":row["reference_type"].as_str().unwrap_or_default(),
                "reference_name":row["reference_name"].as_str().unwrap_or_default(),
                "debit":debit, "credit":credit,
            });
            if let Some(rate) = row.get("exchange_rate") {
                args["exchange_rate"] = rate.clone();
            }
            let rate = client.post_method(EXCHANGE_RATE, &args)
                .map_err(|error| friendly_message(error.as_ref()))?;
            if !truthy(&rate) {
                return Ok(());
            }
            doc["accounts"][index]["exchange_rate"] = rate;
        }
        _ => {}
    }
    let precision = settings.precision(doc);
    let row = &mut doc["accounts"][index];
    for (amount, converted) in [("debit_in_account_currency", "debit"), ("credit_in_account_currency", "credit")] {
        row[converted] = json!(rounded_field(
            number(&row[amount]) * number(&row["exchange_rate"]), converted, row, &precision,
        ));
    }
    update_totals(doc, &precision);
    Ok(())
}

fn apply_party_defaults(client: &ErpClient, doc: &mut Value, index: usize) -> Result<(), String> {
    let row = &doc["accounts"][index];
    if truthy(&row["account"]) || !truthy(&row["party_type"]) || !truthy(&row["party"]) {
        return Ok(());
    }
    if !truthy(&doc["company"]) { return Err("Please select Company".into()); }
    let result = client.post_method(
        "erpnext.accounts.doctype.journal_entry.journal_entry.get_party_account_and_currency",
        &json!({"company":doc["company"], "party_type":row["party_type"], "party":row["party"]}),
    ).map_err(|error| friendly_message(error.as_ref()))?;
    for key in ["account", "account_currency"] {
        if let Some(value) = result.get(key) { doc["accounts"][index][key] = value.clone(); }
    }
    Ok(())
}

pub(super) fn handles_header(doc: &Value, field: &str) -> bool {
    doc["doctype"] == "Journal Entry" && doc["docstatus"] == 0
        && matches!(field, "company" | "apply_tds" | "from_template" | "posting_date")
}

fn apply_company(client: &ErpClient, doc: &mut Value, settings: &TransactionSettings<'_>) -> Result<(), String> {
    doc["tax_withholding_entries"] = json!([]);
    let Some(company) = doc["company"].as_str().filter(|value| !value.is_empty()).map(str::to_owned)
    else { return Ok(()) };
    let cost_center = client.post_method("frappe.client.get_value", &json!({
        "doctype":"Company", "filters":{"name":company}, "fieldname":"cost_center",
    })).map_err(|error| friendly_message(error.as_ref()))?;
    if let (Some(center), Some(rows)) = (cost_center.get("cost_center"), doc["accounts"].as_array_mut()) {
        for row in rows {
            row["cost_center"] = center.clone();
        }
    }
    let has_letter_head = settings.metadata.and_then(|meta| super::frappe_root_meta(meta, "Journal Entry"))
        .is_some_and(|meta| super::frappe_fields(&meta).iter().any(|field| field["fieldname"] == "letter_head"));
    if has_letter_head {
        let defaults = client.get_method("frappe.client.get_value", &[
            ("doctype", "Company"), ("fieldname", "default_letter_head"), ("filters", &company),
        ]).map_err(|error| friendly_message(error.as_ref()))?;
        if truthy(&defaults["default_letter_head"]) {
            doc["letter_head"] = defaults["default_letter_head"].clone();
        }
    }
    Ok(())
}

pub(in crate::frappe_core) fn account_fields(doc: &Value, table: &str, meta: &mut Value) {
    if doc["doctype"] != "Journal Entry" || table != "accounts" {
        return;
    }
    let multi_currency = truthy(&doc["multi_currency"]);
    for field in meta["fields"].as_array_mut().into_iter().flatten() {
        match field["fieldname"].as_str() {
            Some("currency_section" | "account_currency" | "exchange_rate" | "debit" | "credit") =>
                field["hidden"] = json!(u8::from(!multi_currency)),
            Some("debit_in_account_currency") =>
                field["label"] = json!(if multi_currency { "Debit in Account Currency" } else { "Debit" }),
            Some("credit_in_account_currency") =>
                field["label"] = json!(if multi_currency { "Credit in Account Currency" } else { "Credit" }),
            _ => {}
        }
    }
}

pub(super) fn edit_header(
    client: &ErpClient, doc: &mut Value, field: &str, settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    if field == "company" {
        apply_company(client, doc, settings)?;
    } else if field == "apply_tds" {
        doc["tax_withholding_entries"] = json!([]);
    } else if field == "posting_date" && truthy(&doc["multi_currency"])
        && doc["posting_date"].as_str().is_some_and(|value| chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok())
    {
        let count = crate::frappe_write::child_table::child_row_count(doc, "accounts");
        for index in 0..count {
            edit_account(client, doc, index, "posting_date", settings)?;
        }
    } else if field == "from_template" {
        let Some(name) = doc["from_template"].as_str().filter(|value| !value.is_empty()) else { return Ok(()) };
        let template = client.get_method("frappe.client.get", &[("doctype", "Journal Entry Template"), ("name", name)])
            .map_err(|error| friendly_message(error.as_ref()))?;
        let company_changed = template.get("company").is_some_and(|value| doc["company"] != *value);
        for key in ["company", "voucher_type", "naming_series", "is_opening", "multi_currency"] {
            if let Some(value) = template.get(key) { doc[key] = value.clone(); }
        }
        doc["accounts"] = json!([]);
        let child = settings.metadata.and_then(|meta| khitmee_erp::write_path::extract_doctype_meta(meta, "Journal Entry Account"));
        for fields in template["accounts"].as_array().into_iter().flatten().filter_map(Value::as_object) {
            let index = crate::frappe_write::child_table::add_child_row(doc, "accounts", "Journal Entry Account", child.as_ref());
            for (key, value) in fields {
                if !matches!(key.as_str(), "idx" | "name" | "owner" | "parent" | "parenttype" | "parentfield"
                    | "creation" | "modified" | "modified_by" | "doctype" | "docstatus")
                {
                    doc["accounts"][index][key] = value.clone();
                }
            }
            if truthy(&doc["accounts"][index]["account"]) {
                edit_account(client, doc, index, "account", settings)?;
            }
        }
        if company_changed {
            apply_company(client, doc, settings)?;
        }
    }
    Ok(())
}

fn apply_outstanding(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    let row = &doc["accounts"][index];
    let debit = number(&row["debit"]);
    let credit = number(&row["credit"]);
    let eligible = match row["reference_type"].as_str() {
        Some("Purchase Invoice") => debit == 0.0,
        Some("Sales Invoice") => credit == 0.0,
        Some("Journal Entry") => debit == 0.0 && credit == 0.0,
        _ => false,
    };
    if !eligible || !truthy(&row["reference_name"]) {
        return Ok(());
    }
    let mut args = json!({
        "doctype":row["reference_type"], "docname":row["reference_name"], "company":doc["company"],
    });
    for field in ["party", "account", "account_currency"] {
        if let Some(value) = row.get(field) {
            args[field] = value.clone();
        }
    }
    let mut outstanding = client.post_method(
        "erpnext.accounts.doctype.journal_entry.journal_entry.get_outstanding", &json!({"args":args}),
    ).map_err(|error| friendly_message(error.as_ref()))?;
    if let Some(fields) = outstanding.as_object_mut() {
        let trigger = ["debit_in_account_currency", "credit_in_account_currency", "exchange_rate"]
            .into_iter().find(|field| fields.get(*field).is_some_and(|value| row[*field] != *value));
        doc["accounts"][index].as_object_mut().unwrap().append(fields);
        if let Some(field) = trigger {
            edit_account(client, doc, index, field, settings)?;
        }
    }
    Ok(())
}

fn row_difference(row: &Value) -> f64 {
    number(&row["debit"]) - number(&row["credit"])
}

fn fill_difference(row: &mut Value, difference: f64) {
    if difference == 0.0 {
        return;
    }
    let (company_amount, account_amount) = if difference > 0.0 {
        ("credit", "credit_in_account_currency")
    } else {
        ("debit", "debit_in_account_currency")
    };
    row[account_amount] = json!(difference.abs() / number(&row["exchange_rate"]));
    row[company_amount] = json!(difference.abs());
}

pub(super) fn initialize_account(doc: &mut Value, index: usize, boot: Option<&Value>) {
    let difference = number(&doc["difference"]);
    let cost_center = boot.and_then(|boot| {
        let company = doc["company"].as_str()?;
        crate::frappe_core::transaction_defaults::company_doc(boot, company)?.get("cost_center").cloned()
    });
    let rows = doc["accounts"].as_array_mut().unwrap();
    let (existing, added) = rows.split_at_mut(index);
    let row = &mut added[0];
    if row["cost_center"] == ":Company" {
        row["cost_center"] = cost_center.unwrap_or(Value::Null);
    }
    if !truthy(&row["exchange_rate"]) {
        row["exchange_rate"] = json!(1);
    }
    if !truthy(&row["account"]) {
        if let Some(previous) = existing.iter().rev().find(|row| {
            ["account", "party", "party_type"].iter().all(|field| truthy(&row[*field]))
        }) {
            for field in ["account", "party", "party_type", "exchange_rate"] {
                row[field] = previous[field].clone();
            }
        }
    }
    fill_difference(row, difference);
}

pub(super) fn update_totals(doc: &mut Value, precision: &TransactionPrecision<'_>) {
    let mut debit = 0.0;
    let mut credit = 0.0;
    for row in doc["accounts"].as_array().into_iter().flatten() {
        debit += rounded_field(number(&row["debit"]), "debit", row, precision);
        credit += rounded_field(number(&row["credit"]), "credit", row, precision);
    }
    for (field, amount) in [("total_debit", debit), ("total_credit", credit), ("difference", debit - credit)] {
        doc[field] = json!(rounded_field(amount, field, doc, precision));
    }
}


#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskRequest, DeskServer};
    use crate::frappe_core::Route;
    use serde_json::{json, Value};
    use slint::Model;

    #[test]
    fn journal_submitted_actions_map_reversal_and_intercompany_drafts() {
        run_ui(|events| {
            for (action, endpoint, expected, reference) in [
                ("Reverse Journal Entry", "frappe.model.mapper.make_mapped_doc",
                 json!({"method":"erpnext.accounts.doctype.journal_entry.journal_entry.make_reverse_journal_entry",
                        "source_name":"JV-1","args":"","selected_children":"{}"}), "reversal_of"),
                ("Create Inter Company Journal Entry",
                 "erpnext.accounts.doctype.journal_entry.journal_entry.make_inter_company_journal_entry",
                 json!({"name":"JV-1","voucher_type":"Inter Company Journal Entry","company":"Other"}),
                 "inter_company_journal_entry_reference"),
            ] {
                let route = format!("POST /api/method/{endpoint}");
                let handler_route = route.clone();
                let server = DeskServer::new(move |request| {
                    if request.route == handler_route {
                        let mut doc = json!({"doctype":"Journal Entry","name":"new-journal-entry-2",
                            "docstatus":0,"__islocal":1});
                        doc[reference] = json!("JV-1");
                        DeskReply::json(json!({"message":doc}))
                    } else {
                        DeskReply::json(json!({"message":[]}))
                    }
                });
                let fixture = journal_action_fixture(&server, true);
                let app = &fixture.app;
                assert!(app.get_frappe_form_grouped_actions().iter()
                    .chain(app.get_frappe_form_create_actions().iter()).any(|label| label == action));
                app.invoke_frappe_action_selected(action.into());
                if reference == "inter_company_journal_entry_reference" {
                    assert_eq!(app.get_quick_entry_prompt_title(), "Select Company");
                    app.invoke_quick_entry_link_search_requested("company".into(), "Company".into());
                    events.until("company lookup", || server.requests.lock().unwrap().iter()
                        .any(|request| request.route.ends_with("search_link")));
                    app.invoke_quick_entry_field_edited("company".into(), "Other".into());
                    app.invoke_quick_entry_save_clicked();
                }
                events.until(action, || matches!(fixture.desk.borrow().router.current(),
                    Route::NewForm { doctype } if doctype == "Journal Entry"));
                assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()[reference], "JV-1");
                let requests = server.requests.lock().unwrap();
                let request = requests.iter().find(|request| request.route == route).unwrap();
                assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), expected);
                if reference == "inter_company_journal_entry_reference" {
                    let lookup = requests.iter().find(|request| request.route.ends_with("search_link")).unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&lookup.body).unwrap()["filters"],
                        json!([["Company","name","!=","Co"]]));
                }
            }
        });
    }

    fn journal_action_fixture(server: &DeskServer, submitted: bool) -> DeskFixture {
        let doctype = "Journal Entry".to_owned();
        let fixture = DeskFixture::signed_in(&server.url, if submitted {
            Route::Form { doctype: doctype.clone(), name: "JV-1".into() }
        } else { Route::NewForm { doctype: doctype.clone() } });
        {
            let mut state = fixture.state.borrow_mut();
            state.frappe_doctypes = vec![doctype.clone()];
            state.frappe_current_document = if submitted { "JV-1".into() } else { String::new() };
            state.frappe_boot = Some(json!({
                "user":{"can_create":[doctype],"can_write":[doctype]},
                "docs":[{"doctype":":Company","name":"Co","cost_center":"Main - Co"}],
            }));
            state.desk_loads.form_extras = Some(Default::default());
            state.frappe_metadata.insert(doctype.clone(), json!({"docs":[
                {"doctype":"DocType","name":doctype,"fields":[
                    {"fieldname":"naming_series","fieldtype":"Select","default":"JV-A-","options":"JV-A-\nJV-B-"},
                    {"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}]},
                {"doctype":"DocType","name":"Journal Entry Account","fields":[
                    {"fieldname":"cost_center","fieldtype":"Link","options":"Cost Center","default":":Company"}
                ]}
            ]}));
            state.frappe_current_document_payload = Some(json!({
                "doctype":doctype,"name":if submitted {"JV-1"} else {"new-journal-entry-1"},
                "__islocal":u8::from(!submitted),"docstatus":u8::from(submitted),"company":"Co",
                "posting_date":"2026-12-09","voucher_type":"Inter Company Journal Entry",
                "accounts":[{"account":"Old"}]
            }));
            crate::frappe_core::form::repaint_frappe_form(&fixture.app, &mut state);
        }
        fixture
    }

    #[test]
    fn journal_company_change_fetches_cost_center_and_letter_head_and_clears_withholding() {
        use super::super::desk_writes;
        run_ui(|events| {
            const CENTER: &str = "POST /api/method/frappe.client.get_value";
            const LETTER: &str = "GET /api/method/frappe.client.get_value?doctype=Company&fieldname=default_letter_head&filters=Other";
            let server = DeskServer::new(|request| {
                let message = match request.route.as_str() {
                    CENTER if serde_json::from_str::<Value>(&request.body).is_ok_and(|args| args["doctype"] == "Company") =>
                        json!({"cost_center":"Main - O"}),
                    LETTER => json!({"default_letter_head":"Other Letterhead"}),
                    _ if request.route.contains("validate_link_and_fetch") => json!({"name":"Other"}),
                    _ => json!({}),
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = journal_action_fixture(&server, false);
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_metadata.get_mut("Journal Entry").unwrap()["docs"][0]["fields"]
                    .as_array_mut().unwrap().push(json!({"fieldname":"letter_head","fieldtype":"Link","options":"Letter Head"}));
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["tax_withholding_entries"] = json!([{"taxable_amount":50}]);
                doc["accounts"] = json!([{"account":"Old","cost_center":"Main - Co"}, {"account":"Income"}]);
            }
            let is_cost_center = |req: &DeskRequest| {
                req.route == CENTER && serde_json::from_str::<Value>(&req.body)
                    .is_ok_and(|args| args["doctype"] == "Company")
            };
            assert!(!server.requests.lock().unwrap().iter().any(|req| is_cost_center(req) || req.route == LETTER));
            desk_writes::choose_form_link(&fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(),
                "company".into(), "Company".into(), "Other".into());
            events.until("journal company defaults", || !fixture.app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["company"], "Other");
            assert_eq!(doc["accounts"], json!([
                {"account":"Old","cost_center":"Main - O"}, {"account":"Income","cost_center":"Main - O"}
            ]));
            assert_eq!(doc["letter_head"], "Other Letterhead");
            assert_eq!(doc["tax_withholding_entries"], json!([]));
            drop(state);
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()
                ["tax_withholding_entries"] = json!([{"taxable_amount":60}]);
            assert!(desk_writes::edit_transaction_header(&fixture.app, &fixture.state.borrow(),
                &fixture.desk.borrow(), "apply_tds", "Check", "1"));
            events.until("journal apply withholding change", || !fixture.app.get_frappe_form_busy());
            {
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["apply_tds"], 1);
                assert_eq!(doc["tax_withholding_entries"], json!([]));
            }
            let requests = server.requests.lock().unwrap();
            let center = requests.iter().find(|req| is_cost_center(req)).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&center.body).unwrap(),
                json!({"doctype":"Company","filters":{"name":"Other"},"fieldname":"cost_center"}));
            assert_eq!(requests.iter().filter(|req| is_cost_center(req)).count(), 1);
            assert_eq!(requests.iter().filter(|req| req.route == LETTER).count(), 1);
        });
    }

    #[test]
    fn journal_multi_currency_changes_grid_labels_and_modal_visibility_without_rpcs() {
        use super::super::desk_writes;
        run_ui(|_| {
            let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
            let fixture = journal_action_fixture(&server, false);
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                let fields = &mut state.frappe_metadata.get_mut("Journal Entry").unwrap()["docs"][1]["fields"];
                fields.as_array_mut().unwrap().extend([
                    json!({"fieldname":"debit_in_account_currency","fieldtype":"Currency","label":"Debit","in_list_view":1,
                        "options":"account_currency"}),
                    json!({"fieldname":"exchange_rate","fieldtype":"Float","label":"Exchange Rate"}),
                ]);
                state.sysdefaults.default_currency = "MMK".into();
                state.frappe_current_document_payload.as_mut().unwrap()["multi_currency"] = json!(0);
                crate::frappe_core::form::repaint_frappe_form(app, &mut state);
            }
            let label = || app.get_frappe_child_columns().iter()
                .find(|column| column.label.starts_with("Debit")).unwrap().label;
            let hidden = || desk_writes::grid_fields(&fixture.state.borrow(), "accounts").unwrap().1
                ["fields"][2]["hidden"].clone();
            assert_eq!(label(), "Debit");
            assert_eq!(hidden(), 1);
            let initial_requests = server.requests.lock().unwrap().len();
            {
                let mut state = fixture.state.borrow_mut();
                crate::frappe_core::form::edit_frappe_form_field(app, &mut state, "multi_currency", "Check", "1");
                crate::frappe_core::form::render_frappe_form(app, &mut state, true);
            }
            assert_eq!(label(), "Debit in Account Currency");
            assert_eq!(hidden(), 0);
            assert_eq!(server.requests.lock().unwrap().len(), initial_requests);
        });
    }

    #[test]
    fn journal_ledger_opens_general_ledger_with_voucher_dates_and_cancellation_filter() {
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        run_ui(|events| {
            for status in [0, 1, 2] {
                let server = DeskServer::new(|request| match request.route.as_str() {
                    "POST /api/method/frappe.client.get" => DeskReply::json(json!({"message":{
                        "name":"General Ledger","report_type":"Script Report","ref_doctype":"GL Entry",
                        "filters":[
                            {"fieldname":"company","fieldtype":"Link","options":"Company"},
                            {"fieldname":"from_date","fieldtype":"Date"},
                            {"fieldname":"to_date","fieldtype":"Date"},
                            {"fieldname":"voucher_no","fieldtype":"Data"},
                            {"fieldname":"finance_book","fieldtype":"Link","options":"Finance Book"},
                            {"fieldname":"categorize_by","fieldtype":"Select","default":"Categorize by Voucher"},
                            {"fieldname":"include_dimensions","fieldtype":"Check"},
                            {"fieldname":"show_cancelled_entries","fieldtype":"Check"}
                        ]
                    }})),
                    RUN => DeskReply::json(json!({"message":{"result":[],"columns":[]}})),
                    _ => DeskReply::json(json!({"message":{}})),
                });
                let fixture = journal_action_fixture(&server, true);
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    let doc = state.frappe_current_document_payload.as_mut().unwrap();
                    doc["docstatus"] = json!(status);
                    doc["modified"] = json!("2026-12-10 17:54:01.000000");
                    doc["finance_book"] = json!("Management");
                    crate::frappe_core::form::repaint_frappe_form(app, &mut state);
                }
                assert_eq!(app.get_frappe_form_view_actions().iter().any(|label| label == "Ledger"), status > 0);
                assert!(server.requests.lock().unwrap().iter().all(|request| request.route != RUN));
                if status == 0 {
                    continue;
                }
                app.invoke_frappe_action_selected("Ledger".into());
                events.until("journal ledger report", || {
                    server.requests.lock().unwrap().iter().any(|request| request.route == RUN)
                });
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Report { name } if name == "General Ledger"));
                let requests = server.requests.lock().unwrap();
                let run = requests.iter().find(|request| request.route == RUN).unwrap();
                let body: Value = serde_json::from_str(&run.body).unwrap();
                assert_eq!(body["report_name"], "General Ledger");
                assert_eq!(body["filters"], json!({
                    "company":"Co","voucher_no":"JV-1","finance_book":"Management","from_date":"2026-12-09",
                    "to_date":"2026-12-10","show_cancelled_entries":u8::from(status == 2),"include_dimensions":1
                }));
            }
        });
    }

    #[test]
    fn journal_write_off_outstanding_invoices_calls_the_document_button_method() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route == "POST /api/method/run_doc_method" {
                    let url = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                    let args: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    assert_eq!(args.len(), 2);
                    assert_eq!(args["method"], "get_outstanding_invoices");
                    let mut doc: Value = serde_json::from_str(&args["docs"]).unwrap();
                    assert_eq!(doc["voucher_type"], "Write Off Entry");
                    assert_eq!(doc["write_off_based_on"], "Accounts Receivable");
                    assert_eq!(doc["write_off_amount"], 25);
                    doc["accounts"] = json!([
                        {"account":"Receivables","party_type":"Customer","party":"Buyer",
                            "credit_in_account_currency":20,"reference_type":"Sales Invoice","reference_name":"SI-1"},
                        {"debit_in_account_currency":20}
                    ]);
                    return DeskReply::json(json!({"docs":[doc]}));
                }
                DeskReply::json(json!({"message":{}}))
            });
            let fixture = journal_action_fixture(&server, false);
            let app = &fixture.app;
            app.invoke_frappe_action_selected("get_outstanding_invoices".into());
            assert!(server.requests.lock().unwrap().iter().all(|request| request.route != "POST /api/method/run_doc_method"));
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["voucher_type"] = json!("Write Off Entry");
                doc["write_off_based_on"] = json!("Accounts Receivable");
                doc["write_off_amount"] = json!(25);
            }
            app.invoke_frappe_action_selected("get_outstanding_invoices".into());
            events.until("journal write off accounts", || !app.get_frappe_form_busy());
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["accounts"][0]["reference_name"], "SI-1");
            assert_eq!(doc["accounts"][0]["credit_in_account_currency"], 20);
            assert_eq!(doc["accounts"][1]["debit_in_account_currency"], 20);
            assert!(app.get_frappe_form_dirty());
        });
    }

    #[test]
    fn journal_quick_entry_replaces_accounts_and_saves_balanced_draft() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route.ends_with(".get_account_details_and_party_type") {
                    DeskReply::json(json!({"message":{"account_currency":"MMK","exchange_rate":1}}))
                } else if request.route.ends_with(".savedocs") {
                    DeskReply::json(json!({"docs":[{"doctype":"Journal Entry","name":"JV-2","docstatus":0}]}))
                } else {
                    DeskReply::json(json!({"message":{}}))
                }
            });
            let fixture = journal_action_fixture(&server, false);
            let app = &fixture.app;
            assert!(app.get_frappe_form_custom_buttons().iter().any(|label| label == "Quick Entry"));
            app.invoke_frappe_action_selected("Quick Entry".into());
            assert_eq!(app.get_quick_entry_prompt_title(), "Quick Journal Entry");
            for (key, value) in [("debit", "42.50"), ("debit_account", "Cash"),
                ("credit_account", "Income"), ("remark", "e2e-parity-quick"), ("naming_series", "JV-B-")]
            {
                app.invoke_quick_entry_field_edited(key.into(), value.into());
            }
            app.invoke_quick_entry_save_clicked();
            events.until("quick journal saved", || matches!(fixture.desk.borrow().router.current(),
                Route::Form { name, .. } if name == "JV-2"));
            let requests = server.requests.lock().unwrap();
            let details: Vec<_> = requests.iter().filter(|request| request.route
                .ends_with(".get_account_details_and_party_type")).collect();
            assert_eq!(details.len(), 2);
            assert_eq!(serde_json::from_str::<Value>(&details[0].body).unwrap(),
                json!({"account":"Cash","company":"Co","date":"2026-12-09","debit":0.0,"credit":0.0,"exchange_rate":1}));
            let save = requests.iter().find(|request| request.route.ends_with(".savedocs")).unwrap();
            let url = reqwest::Url::parse(&format!("http://localhost/?{}", save.body)).unwrap();
            let form: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(form["action"], "Save");
            let doc: Value = serde_json::from_str(&form["doc"]).unwrap();
            assert_eq!(doc["naming_series"], "JV-B-");
            assert_eq!(doc["custom_remark"], 1);
            assert_eq!(doc["remark"], "e2e-parity-quick");
            assert_eq!(doc["accounts"].as_array().unwrap().len(), 2);
            assert_eq!(doc["accounts"][0]["account"], "Cash");
            assert_eq!(doc["accounts"][0]["cost_center"], "Main - Co");
            assert_eq!(doc["accounts"][0]["debit"].as_f64(), Some(42.5));
            assert_eq!(doc["accounts"][1]["account"], "Income");
            assert_eq!(doc["accounts"][1]["cost_center"], "Main - Co");
            assert_eq!(doc["accounts"][1]["credit"].as_f64(), Some(42.5));
            assert_eq!(doc["difference"].as_f64(), Some(0.0));
        });
    }

    #[test]
    fn journal_draft_actions_use_party_template_posting_date_and_balance_requests() {
        use super::super::desk_writes;
        use std::collections::HashMap;
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route.ends_with(".get_party_account_and_currency") {
                    return DeskReply::json(json!({"message": {"account":"Receivables","account_currency":"MMK"}}));
                }
                if request.route.starts_with("GET /api/method/frappe.client.get?") {
                    return DeskReply::json(json!({"message": {
                        "company":"Co","voucher_type":"Journal Entry","naming_series":"JV-","is_opening":"No","multi_currency":1,
                        "accounts":[{"name":"TEMPLATE-LINE","parent":"TEMPLATE","account":"Bank USD"}]
                    }}));
                }
                if request.route.ends_with(".get_account_details_and_party_type") {
                    return DeskReply::json(json!({"message": {"account_type":"Bank","account_currency":"USD","exchange_rate":2}}));
                }
                if request.route.ends_with(".get_exchange_rate") {
                    return DeskReply::json(json!({"message": 5}));
                }
                if request.route == "POST /api/method/run_doc_method" {
                    let uri = reqwest::Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
                    let args: HashMap<_, _> = uri.query_pairs().into_owned().collect();
                    let mut doc: Value = serde_json::from_str(&args["docs"]).unwrap();
                    doc["accounts"].as_array_mut().unwrap().push(json!({"account":"Offset","credit":60}));
                    doc["total_credit"] = json!(60);
                    doc["difference"] = json!(0);
                    return DeskReply::json(json!({"docs":[doc]}));
                }
                DeskReply::json(json!({"message": {}}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype:"Journal Entry".into(), name:"JV-1".into() });
            let app = &fixture.app;
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Journal Entry".into()];
                state.frappe_current_document = "JV-1".into();
                state.frappe_metadata.insert("Journal Entry".into(), json!({"docs":[
                    {"name":"Journal Entry","fields":[{"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}]},
                    {"name":"Journal Entry Account","fields":[{"fieldname":"party","fieldtype":"Dynamic Link","options":"party_type"}]}
                ]}));
                state.frappe_boot = Some(json!({"docs":[{"doctype":":Company","name":"Co","default_currency":"MMK"}]}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Journal Entry","name":"JV-1","docstatus":0,"company":"Co","posting_date":"2026-12-09",
                    "accounts":[{"doctype":"Journal Entry Account","name":"line","idx":1,"party_type":"Customer"}]
                }));
            }
            app.set_frappe_show_primary_action(true);
            let document = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            app.invoke_frappe_grid_edit("accounts".into(), 0, "party".into(), "Buyer".into());
            events.until("party account defaults", || !app.get_frappe_form_busy());
            assert_eq!(document()["accounts"][0]["account"], "Receivables");
            assert!(desk_writes::edit_transaction_header(app, &fixture.state.borrow(), &fixture.desk.borrow(), "from_template", "Link", "TEMPLATE"));
            events.until("template accounts", || !app.get_frappe_form_busy());
            assert_eq!(document()["accounts"][0]["account_currency"], "USD");
            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["accounts"][0]["debit_in_account_currency"] = json!(12);
            assert!(desk_writes::edit_transaction_header(app, &fixture.state.borrow(), &fixture.desk.borrow(), "posting_date", "Date", "2026-12-10"));
            events.until("posting date exchange rate", || !app.get_frappe_form_busy());
            assert_eq!(document()["naming_series"], "JV-");
            assert_eq!(document()["accounts"][0]["parent"], "JV-1");
            assert_ne!(document()["accounts"][0]["name"], "TEMPLATE-LINE");
            assert_eq!(document()["accounts"][0]["exchange_rate"], 5);
            assert_eq!(document()["total_debit"].as_f64(), Some(60.0));
            app.invoke_frappe_action_selected("get_balance".into());
            events.until("balance document result", || !app.get_frappe_form_busy());
            assert_eq!(document()["accounts"][1]["account"], "Offset");
            assert_eq!(document()["difference"], 0);
            let requests = server.requests.lock().unwrap();
            let party = requests.iter().find(|req| req.route.ends_with(".get_party_account_and_currency")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&party.body).unwrap(),
                json!({"company":"Co","party_type":"Customer","party":"Buyer"}));
            assert!(requests.iter().any(|req| req.route == "GET /api/method/frappe.client.get?doctype=Journal+Entry+Template&name=TEMPLATE"));
            let account = requests.iter().find(|req| req.route.ends_with(".get_account_details_and_party_type")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&account.body).unwrap(), json!({
                "account":"Bank USD","date":"2026-12-09","company":"Co","debit":0.0,"credit":0.0
            }));
            let rate = requests.iter().find(|req| req.route.ends_with(".get_exchange_rate")).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&rate.body).unwrap(), json!({
                "posting_date":"2026-12-10","account":"Bank USD","account_currency":"USD","company":"Co",
                "reference_type":"","reference_name":"","debit":12.0,"credit":0.0,"exchange_rate":2
            }));
            let balance = requests.iter().find(|req| req.route == "POST /api/method/run_doc_method").unwrap();
            let uri = reqwest::Url::parse(&format!("http://localhost/?{}", balance.body)).unwrap();
            let args: HashMap<_, _> = uri.query_pairs().into_owned().collect();
            assert_eq!(args["method"], "get_balance");
            let draft: Value = serde_json::from_str(&args["docs"]).unwrap();
            assert_eq!(draft["difference"].as_f64(), Some(60.0));
            assert_eq!(draft["accounts"].as_array().unwrap().len(), 1);
        });
    }

    #[test]
    fn journal_account_defaults_balance_final_row_and_refresh_bank_exchange_rate() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                let message = if request.route.ends_with(".get_account_details_and_party_type") {
                    json!({"account_type":"Bank","account_currency":"USD","party_type":"",
                        "party":"","bank_account":"BANK-1","exchange_rate":2})
                } else if request.route.ends_with(".get_outstanding") {
                    json!({"credit_in_account_currency":25, "exchange_rate":1, "party_type":"Customer",
                        "party":"Buyer", "reference_due_date":"2026-12-31"})
                } else {
                    json!(4)
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = DeskFixture::signed_in(&server.url,
                Route::Form { doctype:"Journal Entry".into(), name:"JV-1".into() });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Journal Entry".into()];
                state.frappe_current_document = "JV-1".into();
                state.frappe_metadata.insert("Journal Entry".into(), json!({"docs":[
                    {"name":"Journal Entry","fields":[
                        {"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}
                    ]},
                    {"name":"Journal Entry Account","fields":[
                        {"fieldname":"account","fieldtype":"Link","options":"Account","in_list_view":1},
                        {"fieldname":"credit_in_account_currency","fieldtype":"Currency","in_list_view":1},
                        {"fieldname":"reference_name","fieldtype":"Dynamic Link","options":"reference_type"}
                    ]}
                ]}));
                state.frappe_boot = Some(json!({"docs":[
                    {"doctype":":Company","name":"Co","default_currency":"MMK"}
                ],"sysdefaults":{"currency_precision":2}, "user":{"can_write":["Journal Entry"]}}));
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Journal Entry","name":"JV-1","docstatus":0,"company":"Co",
                    "posting_date":"2026-12-09","multi_currency":1,
                    "accounts":[
                        {"doctype":"Journal Entry Account","name":"first","idx":1,"debit":120,"credit":0,
                            "account":"Receivables","account_currency":"MMK","reference_type":"Sales Invoice",
                            "debit_in_account_currency":120,"party":"Buyer"},
                        {"doctype":"Journal Entry Account","name":"second","idx":2,"account":"",
                            "debit_in_account_currency":0,"credit_in_account_currency":0,"exchange_rate":1}
                    ]
                }));
            }
            let app = &fixture.app;
            app.set_frappe_show_primary_action(true);
            app.invoke_frappe_grid_edit("accounts".into(), 1, "account".into(), "Bank USD".into());
            events.until("journal account details", || !app.get_frappe_form_busy());
            let read = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let balanced = read();
            let row = &balanced["accounts"][1];
            assert_eq!(row["account_currency"], "USD");
            assert_eq!(row["bank_account"], "BANK-1");
            assert_eq!(row["credit_in_account_currency"].as_f64(), Some(60.0));
            assert_eq!(row["credit"].as_f64(), Some(120.0));
            assert_eq!(balanced["total_debit"].as_f64(), Some(120.0));
            assert_eq!(balanced["total_credit"].as_f64(), Some(120.0));
            assert_eq!(balanced["difference"].as_f64(), Some(0.0));

            app.invoke_frappe_grid_open("accounts".into(), 1);
            app.invoke_child_modal_field_edited("credit_in_account_currency".into(), "25".into());
            app.invoke_child_modal_field_committed("credit_in_account_currency".into(), "25".into());
            events.until("journal bank exchange rate", || !app.get_frappe_form_busy());
            let converted = read();
            assert_eq!(converted["accounts"][1]["exchange_rate"].as_f64(), Some(4.0));
            assert_eq!(converted["total_credit"].as_f64(), Some(100.0));
            assert_eq!(converted["difference"].as_f64(), Some(20.0));

            app.invoke_frappe_grid_edit("accounts".into(), 0, "reference_name".into(), "SI-1".into());
            events.until("journal reference outstanding", || !app.get_frappe_form_busy());
            let outstanding = read();
            assert_eq!(outstanding["accounts"][0]["reference_due_date"], "2026-12-31");
            assert_eq!(outstanding["accounts"][0]["party_type"], "Customer");
            assert_eq!(outstanding["total_credit"].as_f64(), Some(125.0));
            assert_eq!(outstanding["difference"].as_f64(), Some(-5.0));

            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()
                ["accounts"][0]["reference_type"] = json!("Sales Order");
            app.invoke_frappe_grid_edit("accounts".into(), 0, "reference_name".into(), "SO-1".into());
            events.until("journal order reference", || !app.get_frappe_form_busy());
            let order = read();
            assert_eq!(order["accounts"][0]["reference_name"], "SO-1");
            assert_eq!(order["total_credit"], outstanding["total_credit"]);

            let requests = server.requests.lock().unwrap();
            let relevant: Vec<_> = requests.iter().filter(|req| req.route.contains("journal_entry.")).collect();
            assert_eq!(relevant.len(), 3);
            assert_eq!(relevant[0].route, "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_account_details_and_party_type");
            assert_eq!(serde_json::from_str::<Value>(&relevant[0].body).unwrap(), json!({
                "account":"Bank USD","date":"2026-12-09","company":"Co","debit":0.0,"credit":0.0,
                "exchange_rate":1,
            }));
            assert_eq!(relevant[1].route, "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_exchange_rate");
            assert_eq!(serde_json::from_str::<Value>(&relevant[1].body).unwrap(), json!({
                "posting_date":"2026-12-09","account":"Bank USD","account_currency":"USD",
                "company":"Co","reference_type":"","reference_name":"","debit":0.0,"credit":25.0,
                "exchange_rate":2,
            }));
            assert_eq!(relevant[2].route, "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_outstanding");
            assert_eq!(serde_json::from_str::<Value>(&relevant[2].body).unwrap(), json!({"args":{
                "doctype":"Sales Invoice","docname":"SI-1","party":"Buyer","account":"Receivables",
                "account_currency":"MMK","company":"Co",
            }}));
        });
    }
}
