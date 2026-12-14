use super::*;
use super::super::form::set_edited_field;
use super::super::list::frappe_js_truthy as truthy;
use crate::frappe_core::transaction_totals::TransactionSettings;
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
    const DEFAULT_ACCOUNT: &str =
        "erpnext.accounts.doctype.journal_entry.journal_entry.get_default_bank_cash_account";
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
    let response = retry_when_busy(|| client.get_method(DEFAULT_ACCOUNT, &[
        ("account_type", account_type), ("company", company),
    ])).map_err(|err| friendly_message(err.as_ref()))?;
    if !truthy(&response["account"]) {
        return Ok(());
    }
    let idx = add_child_row(doc, "accounts", "Journal Entry Account", child);
    let row = &mut doc["accounts"][idx];
    for field in ["account", "account_type", "account_currency", "balance"] {
        if let Some(value) = response.get(field) {
            row[field] = value.clone();
        }
    }
    journal_entry::edit_account(client, doc, idx, "account", settings)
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
                let message = if req.route.contains("account_type=Bank") {
                    json!({"account":"Main Bank", "account_type":"Bank", "account_currency":"MMK", "balance":8000})
                } else if req.route.contains("account_type=Cash") {
                    json!({"account":"Cash Box", "account_type":"Cash", "account_currency":"MMK", "balance":4500})
                } else {
                    json!({"party_type":"","account_currency":"MMK",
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
            for label in ["Credit Card Entry", "Opening Entry", "Write Off Entry", "Exchange Rate Revaluation"] {
                assert!(edit(label));
                events.until("journal voucher without a default account", || !app.get_frappe_form_busy());
                assert!(server.requests.lock().unwrap().iter().all(|req| !req.route.contains("journal_entry.")));
            }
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
            {
                let mut state = fixture.state.borrow_mut();
                let doc = state.frappe_current_document_payload.as_mut().unwrap();
                doc["accounts"] = json!([]);
                doc["voucher_type"] = json!("Journal Entry");
            }
            assert!(edit("Bank Entry"));
            events.until("journal bank default", || !app.get_frappe_form_busy());
            let bank = read();
            assert_eq!(bank["accounts"][0]["account"], "Main Bank");
            assert_eq!(bank["accounts"][0]["balance"], 8000);
            assert_eq!(bank["accounts"][0]["exchange_rate"], 1);
            let requests = server.requests.lock().unwrap();
            let relevant: Vec<_> = requests.iter().filter(|req| req.route.contains("journal_entry.")).collect();
            assert_eq!(relevant.len(), 4);
            assert_eq!(relevant[0].route, "GET /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_default_bank_cash_account?account_type=Cash&company=Co");
            assert_eq!(relevant[1].route, "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_account_details_and_party_type");
            assert_eq!(serde_json::from_str::<Value>(&relevant[1].body).unwrap(), json!({
                "account":"Cash Box","date":"2026-12-09","company":"Co","debit":0.0,"credit":0.0,
            }));
            assert_eq!(relevant[2].route, "GET /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_default_bank_cash_account?account_type=Bank&company=Co");
            assert_eq!(relevant[3].route, relevant[1].route);
            assert_eq!(serde_json::from_str::<Value>(&relevant[3].body).unwrap(), json!({
                "account":"Main Bank","date":"2026-12-09","company":"Co","debit":0.0,"credit":0.0,
            }));
        });
    }
}
