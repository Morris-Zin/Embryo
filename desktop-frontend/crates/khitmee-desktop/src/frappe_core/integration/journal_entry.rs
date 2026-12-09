use super::{friendly_message, ErpClient};
use crate::frappe_core::boot::frappe_company_currency;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionPrecision, TransactionSettings};
use serde_json::{json, Value};

pub(super) fn handles(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == "Journal Entry" && table == "accounts"
        && matches!(field, "account" | "debit_in_account_currency" | "credit_in_account_currency" | "exchange_rate" | "reference_name")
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
            let mut details = client.post_method(ACCOUNT_DETAILS, &args)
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

pub(super) fn initialize_account(doc: &mut Value, index: usize) {
    let difference = number(&doc["difference"]);
    let rows = doc["accounts"].as_array_mut().unwrap();
    let (existing, added) = rows.split_at_mut(index);
    let row = &mut added[0];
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
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use crate::frappe_core::Route;
    use serde_json::{json, Value};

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
