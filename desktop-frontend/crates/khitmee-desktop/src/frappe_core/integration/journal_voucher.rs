use super::*;
use super::super::form::set_edited_field;
use super::super::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{rounded_field, TransactionSettings};
use crate::frappe_write::child_table::add_child_row;
use khitmee_erp::views::retry_when_busy;
use serde_json::{json, Value};

pub(super) fn edit(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, key: &str, fieldtype: &str, text: &str,
) -> bool {
    let Some(mut doc) = state.frappe_current_document_payload.as_ref()
        .filter(|doc| doc["doctype"] == "Journal Entry" && key == "voucher_type").cloned()
    else { return false };
    if app.get_frappe_form_busy() || !set_edited_field(&mut doc, key, fieldtype, text) {
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return false };
    let child = desk_writes::grid_fields(state, "accounts").map(|(_, child)| child);
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Journal Entry").cloned();
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref() };
        doc["__unsaved"] = json!(1);
        let result = apply_default(&client, &mut doc, child.as_ref(), &settings);
        (doc, result)
    }, move |app, state, _, (doc, result)| {
        state.frappe_current_document_payload = Some(doc);
        desk_writes::refresh_grid(app, state);
        if let Err(error) = result {
            show_frappe_form_error(app, "Default account", &error);
        }
    })
}

fn apply_default(
    client: &ErpClient, doc: &mut Value, child: Option<&Value>, settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    const BASE: &str = "erpnext.accounts.doctype.journal_entry.journal_entry.";
    let account_type = match doc["voucher_type"].as_str() {
        Some("Bank Entry") => "Bank",
        Some("Cash Entry") => "Cash",
        _ => return Ok(()),
    };
    let Some(company) = doc["company"].as_str().filter(|name| !name.is_empty()) else { return Ok(()) };
    let rows = doc["accounts"].as_array().map(Vec::as_slice).unwrap_or_default();
    if rows.len() > 1 || rows.first().is_some_and(|row| truthy(&row["account"])) {
        return Ok(());
    }
    let default_method = format!("{BASE}get_default_bank_cash_account");
    let response = retry_when_busy(|| client.get_method(&default_method, &[
        ("account_type", account_type), ("company", company),
    ])).map_err(|err| friendly_message(err.as_ref()))?;
    let Some(account) = response["account"].as_str().filter(|name| !name.is_empty()) else { return Ok(()) };
    let previous_debit = rows.first().map_or(0.0, |row| number(&row["debit"]));
    let previous_credit = rows.first().map_or(0.0, |row| number(&row["credit"]));
    let idx = add_child_row(doc, "accounts", "Journal Entry Account", child);
    let row = &mut doc["accounts"][idx];
    for field in ["account", "account_type", "account_currency", "balance"] {
        if let Some(value) = response.get(field) {
            row[field] = value.clone();
        }
    }
    let row = &doc["accounts"][idx];
    let mut args = json!({
        "account":account, "date":doc["posting_date"], "company":doc["company"],
        "debit":number(&row["debit_in_account_currency"]), "credit":number(&row["credit_in_account_currency"]),
    });
    if let Some(rate) = row.get("exchange_rate").filter(|rate| truthy(rate)) {
        args["exchange_rate"] = rate.clone();
    }
    if !truthy(&doc["posting_date"]) {
        return Err("Please select Posting Date first".into());
    }
    let details_method = format!("{BASE}get_account_details_and_party_type");
    let mut details = retry_when_busy(|| client.post_method(&details_method, &args))
        .map_err(|err| friendly_message(err.as_ref()))?;
    if let Some(fields) = details.as_object_mut().filter(|fields| !fields.is_empty()) {
        let precision = settings.precision(doc);
        let row = &mut doc["accounts"][idx];
        row.as_object_mut().unwrap().append(fields);
        let rate = number(&row["exchange_rate"]);
        let difference = previous_debit - previous_credit;
        if difference != 0.0 && rate != 0.0 {
            let field = if difference > 0.0 { "credit_in_account_currency" } else { "debit_in_account_currency" };
            row[field] = json!(difference.abs() / rate);
        }
        for (amount, field) in [("debit_in_account_currency", "debit"), ("credit_in_account_currency", "credit")] {
            row[field] = json!(rounded_field(number(&row[amount]) * rate, field, row, &precision));
        }
        let total_debit = previous_debit + number(&row["debit"]);
        let total_credit = previous_credit + number(&row["credit"]);
        for (field, value) in [("total_debit", total_debit), ("total_credit", total_credit), ("difference", total_debit - total_credit)] {
            doc[field] = json!(rounded_field(value, field, doc, &precision));
        }
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::super::{desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer}, desk_writes};
    use crate::frappe_core::Route;
    use serde_json::{json, Value};

    #[test]
    fn journal_voucher_type_defaults_company_bank_cash_only_for_empty_accounts() {
        run_ui(|events| {
            let server = DeskServer::new(|req| {
                let message = if req.route.contains("get_default_bank_cash_account") {
                    json!({"account":"Cash Box", "account_type":"Cash", "account_currency":"MMK", "balance":4500})
                } else {
                    json!({"party_type":"","account_type":"Cash","account_currency":"MMK",
                        "bank_account":null,"exchange_rate":1,"party":""})
                };
                DeskReply::json(json!({"message":message}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype:"Journal Entry".into(),name:"JV-1".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes = vec!["Journal Entry".into()];
                state.frappe_current_document = "JV-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Journal Entry","name":"JV-1","docstatus":0,"company":"Co",
                    "posting_date":"2026-12-09","voucher_type":"Journal Entry","accounts":[{"account":""}],
                }));
            }
            let app = &fixture.app;
            let edit = |value| desk_writes::edit_transaction_header(app, &fixture.state.borrow(),
                &fixture.desk.borrow(), "voucher_type", "Select", value);
            assert!(edit("Cash Entry"));
            events.until("journal cash default", || !app.get_frappe_form_busy());
            let read = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let cash = read();
            assert_eq!(cash["voucher_type"], "Cash Entry");
            assert_eq!(cash["accounts"][0]["account"], "");
            assert_eq!(cash["accounts"][1]["account"], "Cash Box");
            assert_eq!(cash["accounts"][1]["balance"], 4500);
            assert_eq!(cash["accounts"][1]["exchange_rate"], 1);

            assert!(edit("Bank Entry"));
            events.until("journal voucher with filled account", || !app.get_frappe_form_busy());
            assert_eq!(read()["accounts"], cash["accounts"]);
            assert_eq!(read()["voucher_type"], "Bank Entry");
            let requests = server.requests.lock().unwrap();
            let relevant: Vec<_> = requests.iter().filter(|req| req.route.contains("journal_entry.")).collect();
            assert_eq!(relevant.len(), 2);
            assert_eq!(relevant[0].route, "GET /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_default_bank_cash_account?account_type=Cash&company=Co");
            assert_eq!(relevant[1].route, "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_account_details_and_party_type");
            assert_eq!(serde_json::from_str::<Value>(&relevant[1].body).unwrap(), json!({
                "account":"Cash Box","date":"2026-12-09","company":"Co","debit":0.0,"credit":0.0,
            }));
        });
    }
}
