use super::*;
use crate::frappe_core::form::{repaint_frappe_form, set_form_feedback};
use crate::frappe_write::state::{json_value_to_display_string, QuickEntryState};
use khitmee_erp::ErpResult;
use serde_json::{json, Value};

pub(crate) const DOCTYPE: &str = "Payment Reconciliation";
const FETCH: &str = "Get Unreconciled Entries";
const ALLOCATE: &str = "Allocate";
const RECONCILE: &str = "Reconcile";
const DIFFERENCE: &str = "Select Difference Account";
const ACCOUNT: &str = "receivable_payable_account";
const DIMENSIONS: &str = "erpnext.accounts.doctype.payment_reconciliation.payment_reconciliation.get_queries_for_dimension_filters";
const RUNNING: &str = "erpnext.accounts.doctype.process_payment_reconciliation.process_payment_reconciliation.is_any_doc_running";
const TABLES: [&str; 3] = ["invoices", "payments", "allocation"];

fn rows<'a>(doc: &'a Value, table: &str) -> &'a [Value] {
    doc[table].as_array().map(Vec::as_slice).unwrap_or_default()
}

pub(in crate::frappe_core) fn fixed_table(doc: &Value, table: &str) -> bool {
    doc["doctype"] == DOCTYPE && TABLES.contains(&table)
}

fn clear_tables(doc: &mut Value) {
    for table in TABLES {
        doc[table] = json!([]);
    }
}

fn reset(doc: &mut Value, company: &str) {
    doc["company"] = json!(company);
    for key in ["party_type", "party", ACCOUNT] {
        doc[key] = json!("");
    }
    clear_tables(doc);
}

pub(in crate::frappe_core) fn onload(doc: &mut Value, boot: Option<&Value>) {
    let boot = boot.unwrap_or(&Value::Null);
    let company = crate::frappe_core::transaction_defaults::user_default(&boot["user"]["defaults"]["company"])
        .or_else(|| boot["sysdefaults"]["company"].as_str()).unwrap_or_default();
    reset(doc, company);
}

pub(in crate::frappe_core) fn buttons(doc: &Value) -> Vec<&'static str> {
    if doc["doctype"] != DOCTYPE {
        return Vec::new();
    }
    [
        (frappe_truthy(doc.get(ACCOUNT)), FETCH),
        (!rows(doc, "invoices").is_empty() && !rows(doc, "payments").is_empty(), ALLOCATE),
        (!rows(doc, "allocation").is_empty(), RECONCILE),
    ].into_iter().filter_map(|(visible, label)| visible.then_some(label)).collect()
}

fn find_account(client: &ErpClient, doc: &mut Value) -> ErpResult<()> {
    if !frappe_truthy(doc.get("party_type")) || !frappe_truthy(doc.get("party")) {
        return Ok(());
    }
    let accounts = client.post_method("erpnext.accounts.party.get_party_account", &json!({
        "company": doc["company"], "party_type": doc["party_type"], "party": doc["party"],
        "include_advance": 1,
    }))?;
    if let Some(account) = accounts.as_str() {
        doc[ACCOUNT] = json!(account);
    } else if let Some(accounts) = accounts.as_array() {
        doc[ACCOUNT] = accounts.first().cloned().unwrap_or_default();
        doc["default_advance_account"] = accounts.get(1).cloned().unwrap_or_default();
    }
    Ok(())
}

fn returned_doc(response: &Value) -> Option<Value> {
    response["docs"].as_array()?.iter()
        .find(|doc| doc["doctype"] == DOCTYPE && doc["name"] == DOCTYPE).cloned()
}

fn fetch(client: &ErpClient, doc: &mut Value) -> ErpResult<Option<&'static str>> {
    doc["allocation"] = json!([]);
    let result = client.call_desk_document_method(doc, "get_unreconciled_entries", &Value::Null)?;
    *doc = returned_doc(&result).ok_or("Desk did not return the Payment Reconciliation form")?;
    Ok(match (rows(doc, "invoices").is_empty(), rows(doc, "payments").is_empty()) {
        (true, true) => Some("No Unreconciled Invoices and Payments found for this party and account"),
        (true, false) => Some("No Outstanding Invoices found for this party"),
        (false, true) => Some("No Unreconciled Payments found for this party"),
        _ => None,
    })
}

pub(super) fn from_party(client: &ErpClient, company: &str, party_type: &str, party: &str) -> ErpResult<(Value, Option<String>)> {
    let mut doc = client.load_single_doc(DOCTYPE)?.doc;
    if doc["doctype"] != DOCTYPE || doc["name"] != DOCTYPE {
        return Err("Desk did not return the Payment Reconciliation form".into());
    }
    reset(&mut doc, company);
    doc["party_type"] = json!(party_type);
    doc["party"] = json!(party);
    let result = find_account(client, &mut doc).and_then(|()| {
        if frappe_truthy(doc.get(ACCOUNT)) { fetch(client, &mut doc) } else { Ok(None) }
    });
    let feedback = match result {
        Ok(message) => message.map(str::to_owned),
        Err(error) => Some(friendly_message(error.as_ref())),
    };
    Ok((doc, feedback))
}

fn party_filter(doc: &Value) -> Value {
    json!({"company": doc["company"], "party_type": doc["party_type"],
        "party": doc["party"], (ACCOUNT): doc[ACCOUNT]})
}

pub(in crate::frappe_core) fn refresh(app: &AppWindow, state: &mut PilotState) {
    let Some(doc) = state.frappe_current_document_payload.clone().filter(|doc| doc["doctype"] == DOCTYPE) else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let context = party_filter(&doc);
    app.set_frappe_reconciliation_job("".into());
    set_form_feedback(app, state, "");
    spawn_desk_background(app, &state.desk_loads.reconciliation_refresh, move || {
        let dimensions = client.post_method(DIMENSIONS, &json!({"company": doc["company"]})).unwrap_or_default();
        let job = (frappe_truthy(doc.get(ACCOUNT)) && client.call_document_method(&doc, "is_auto_process_enabled", &Value::Null)
            .is_ok_and(|value| !value.is_object() && frappe_truthy(Some(&value))))
            .then(|| client.post_method(RUNNING, &json!({"for_filter": context})).ok())
            .flatten().and_then(|value| value.as_str().filter(|job| !job.is_empty()).map(str::to_owned));
        (context, dimensions, job)
    }, |app, state, _, (context, dimensions, job)| {
        if state.frappe_current_document_payload.as_ref().is_some_and(|doc| doc["doctype"] == DOCTYPE && party_filter(doc) == context) {
            state.desk_loads.reconciliation_dimensions = Some((context["company"].clone(), dimensions));
            if let Some(job) = job {
                app.set_frappe_reconciliation_job(job.as_str().into());
                set_form_feedback(app, state, &format!("Payment Reconciliation Job: {job} is running for this party. Can't reconcile now."));
            }
        }
    });
}

pub(crate) fn edit_header(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers,
    key: &str, fieldtype: &str, text: &str) -> bool {
    if active_frappe_doctype(state) != DOCTYPE || !matches!(key, "company" | "party_type" | "party" | ACCOUNT | "invoice_name" | "payment_name") {
        return false;
    }
    let had_party = state.frappe_current_document_payload.as_ref().is_some_and(|doc| frappe_truthy(doc.get("party")));
    if app.get_frappe_form_busy() || !edit_frappe_form_field(app, state, key, fieldtype, text) {
        return true;
    }
    if matches!(key, "invoice_name" | "payment_name") {
        run(app, state, desk, FETCH);
        return true;
    }
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return true };
    if matches!(key, "company" | "party_type") { doc["party"] = json!(""); }
    if matches!(key, "company" | "party") || (key == "party_type" && had_party) { doc[ACCOUNT] = json!(""); }
    if key != "party_type" || had_party { clear_tables(doc); }
    let mut doc = doc.clone();
    repaint_frappe_form(app, state);
    if let Some(client) = state.erp_client.clone().filter(|_| key == "party" && frappe_truthy(doc.get("party"))) {
        spawn_form_operation(app, desk, move || {
            let result = find_account(&client, &mut doc);
            (doc, result)
        }, |app, state, _, (doc, result)| {
            state.frappe_current_document_payload = Some(doc);
            repaint_frappe_form(app, state);
            refresh(app, state);
            if let Err(error) = result { message(app, &friendly_message(error.as_ref())); }
        });
    } else {
        refresh(app, state);
    }
    true
}

pub(super) fn message(app: &AppWindow, text: &str) {
    app.set_frappe_message_title("Message".into());
    app.set_frappe_message_text(text.into());
    app.set_frappe_message_open(true);
}

fn selected(doc: &Value, table: &str) -> Vec<Value> {
    let checked: Vec<_> = rows(doc, table).iter().filter(|row| frappe_truthy(row.get("__checked"))).cloned().collect();
    if checked.is_empty() { rows(doc, table).to_vec() } else { checked }
}

fn run(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, action: &str) -> bool {
    let Some(mut doc) = state.frappe_current_document_payload.clone()
        .filter(|doc| doc["doctype"] == DOCTYPE) else { return false };
    if !matches!(action, FETCH | ALLOCATE | RECONCILE) { return false }
    if app.get_frappe_form_busy() { return true }
    if !buttons(&doc).contains(&action) && action != FETCH { return true }
    let Some(client) = state.erp_client.clone() else { return true };
    let (method, args) = match action {
        FETCH => {
            if let Some(current) = state.frappe_current_document_payload.as_mut() { current["allocation"] = json!([]); }
            repaint_frappe_form(app, state);
            ("get_unreconciled_entries", Value::Null)
        }
        ALLOCATE => ("allocate_entries", json!({"payments": selected(&doc, "payments"), "invoices": selected(&doc, "invoices")})),
        _ => ("reconcile", Value::Null),
    };
    spawn_form_operation(app, desk, move || -> ErpResult<_> {
        if method == "get_unreconciled_entries" {
            let feedback = fetch(&client, &mut doc)?;
            return Ok((doc, feedback.map(str::to_owned)));
        }
        let result = client.call_desk_document_method(&doc, method, &args)?;
        let mut doc = returned_doc(&result).ok_or("Desk did not return the Payment Reconciliation form")?;
        let feedback = if method == "reconcile" {
            doc["allocation"] = json!([]);
            Some(if result.get("_server_messages").is_some() { khitmee_erp::compact_error(&result) }
                else { "Successfully Reconciled".into() })
        } else { None };
        Ok((doc, feedback))
    }, move |app, state, _, result| match result {
        Ok((doc, feedback)) => {
            state.frappe_current_document_payload = Some(doc);
            repaint_frappe_form(app, state);
            if method != "get_unreconciled_entries" || feedback.is_none() { refresh(app, state); }
            if let Some(feedback) = feedback { message(app, &feedback); }
        }
        Err(error) => message(app, &friendly_message(error.as_ref())),
    });
    true
}

pub(super) fn handles_amount(doc: &Value, table: &str, key: &str) -> bool {
    doc["doctype"] == DOCTYPE && table == "allocation" && key == "allocated_amount"
}

pub(super) fn edit_amount(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, index: usize) {
    let Some(client) = state.erp_client.clone() else { return };
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
    let Some(row) = doc["allocation"].get(index).cloned() else { return };
    let matches = |table, key: &str| rows(doc, table).iter().filter(|entry| entry[key] == row[key]).cloned().collect::<Vec<_>>();
    let (payments, invoices) = (matches("payments", "reference_name"), matches("invoices", "invoice_number"));
    let Some(payment) = payments.first() else { return };
    if invoices.is_empty() { return }
    let mut remaining = number(&payment["amount"]);
    for entry in doc["allocation"].as_array_mut().into_iter().flatten() {
        let amount = number(&entry["allocated_amount"]);
        if entry["reference_name"] == row["reference_name"] && remaining != 0.0 && amount <= remaining {
            entry["amount"] = json!(remaining);
            remaining -= amount;
        }
    }
    let doc = doc.clone();
    let args = json!({"payment_entry": payments, "invoice": invoices, "allocated_amount": row["allocated_amount"]});
    spawn_form_operation(app, desk, move || client.call_desk_document_method(&doc, "calculate_difference_on_allocation_change", &args),
        move |app, state, desk, result| match result {
            Ok(response) => {
                if let Some(mut doc) = returned_doc(&response) {
                    if frappe_truthy(response.get("message")) { doc["allocation"][index]["difference_amount"] = response["message"].clone(); }
                    state.frappe_current_document_payload = Some(doc);
                }
                repaint_frappe_form(app, state);
                super::desk_writes::refresh_grid_modal(app, state, desk, "allocation", index);
                if frappe_truthy(response.get("message")) { refresh(app, state); }
            }
            Err(error) => message(app, &friendly_message(error.as_ref())),
        });
}

fn number(value: &Value) -> f64 {
    crate::frappe_report::format::value_as_f64(value).unwrap_or_default()
}

pub(super) fn invoke(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    if action == "Open Reconciliation Job" && active_frappe_doctype(state) == DOCTYPE {
        let job = app.get_frappe_reconciliation_job();
        if !job.is_empty() {
            navigate_and_load(app, state, desk, Route::Form {
                doctype: "Process Payment Reconciliation".into(),
                name: job.to_string(),
            });
        }
        return true;
    }
    let doc = state.frappe_current_document_payload.as_ref().filter(|doc| doc["doctype"] == DOCTYPE && action == RECONCILE);
    if let Some(doc) = doc {
        // ERPNext payment_reconciliation.js reconcile()
        let mut prompt = QuickEntryState { doctype: DIFFERENCE.into(), title: DIFFERENCE.into(),
            primary_action: "Reconcile Entries".into(), open: true, draft_doc: json!({}),
            description: "New Journal Entry will be posted for the difference amount. The Posting Date can be modified.".into(),
            ..Default::default() };
        for (index, row) in rows(doc, "allocation").iter().enumerate().filter(|(_, row)| frappe_truthy(row.get("difference_amount"))) {
            for (field, label, fieldtype, options, required, read_only) in [
                ("reference_name", "Voucher No", "Data", "", false, true),
                ("gain_loss_posting_date", "Posting Date", "Date", "", true, false),
                ("difference_account", "Difference Account", "Link", "Account", true, false),
                ("difference_amount", "Difference Amount", "Currency", "", false, true),
            ] {
                let key = format!("{field}:{index}");
                let value = json_value_to_display_string(row.get(field));
                prompt.draft_doc[&key] = row.get(field).cloned().unwrap_or(Value::Null);
                prompt.fields.push(DialogFieldSpec { key, label: label.into(),
                    fieldtype: fieldtype.into(), options: options.into(), value, required,
                    description: String::new(), checked: false, read_only });
            }
        }
        if !prompt.fields.is_empty() {
            if !app.get_frappe_form_busy() && !desk.write.state.quick_entry.open {
                desk.write.state.quick_entry = prompt;
            }
            return true;
        }
    }
    run(app, state, desk, action)
}

pub(super) fn difference_query(doc: &Value, quick: &QuickEntryState, key: &str) -> Option<Value> {
    (quick.open && quick.doctype == DIFFERENCE && key.starts_with("difference_account:"))
        .then(|| json!({"filters": {"company": doc["company"], "is_group": 0}}))
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) -> bool {
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.doctype != DIFFERENCE { return false }
    if let Some(field) = prompt.fields.iter().find(|field| field.required && !frappe_truthy(prompt.draft_doc.get(&field.key))) {
        prompt.error_message = format!("{} is required.", field.label);
    } else if let Some(mut doc) = state.frappe_current_document_payload.clone().filter(|doc| doc["doctype"] == DOCTYPE) {
        for field in &prompt.fields {
            if let Some((key, index)) = field.key.split_once(':').and_then(|(key, i)| Some((key, i.parse::<usize>().ok()?))) {
                doc["allocation"][index][key] = prompt.draft_doc[&field.key].clone();
            }
        }
        prompt.close();
        desk.write.dismiss_link_popup();
        state.frappe_current_document_payload = Some(doc);
        run(app, state, desk, RECONCILE);
    }
    sync_write_dialogs_to_ui(app, desk);
    true
}

#[cfg(test)]
#[path = "payment_reconciliation_tests.rs"]
mod tests;
