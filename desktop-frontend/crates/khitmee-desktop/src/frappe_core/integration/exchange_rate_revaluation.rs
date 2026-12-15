use super::{friendly_message, page_head, show_alert, spawn_form_operation, spawn_form_write, AppWindow, ErpClient, FullDeskControllers, PilotState};
use crate::frappe_core::{
    boot::{frappe_decode_html_entities, frappe_html_description_text},
    form::{edit_frappe_form_field, repaint_frappe_form},
    list::{frappe_js_number as number, frappe_js_truthy},
    transaction_totals::{rounded_field, TransactionPrecision, TransactionSettings},
};
use crate::frappe_write::child_table::add_child_row;
use khitmee_erp::views::retry_when_busy;
use serde_json::{json, Value};

#[cfg(test)]
#[path = "exchange_rate_revaluation_tests.rs"]
mod tests;

const DOCTYPE: &str = "Exchange Rate Revaluation";
const CHILD_DOCTYPE: &str = "Exchange Rate Revaluation Account";
const ROUNDING_LOSS_ERROR: &str = "Rounding Loss Allowance should be between 0 and 1";
const ACCOUNT_DETAILS: &str = "erpnext.accounts.doctype.exchange_rate_revaluation.exchange_rate_revaluation.get_account_details";

#[derive(Clone, Copy, PartialEq)]
pub(in crate::frappe_core) enum JournalAction {
    Create,
    Reverse,
}

impl JournalAction {
    pub(in crate::frappe_core) fn label(self) -> &'static str {
        match self {
            Self::Create => "Journal Entries",
            Self::Reverse => "Reversal Journal Entries",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Create => "make_jv_entries",
            Self::Reverse => "make_reverse_journal",
        }
    }
}

pub(in crate::frappe_core) fn action_on_refresh(client: &ErpClient, doc: &Value) -> Option<JournalAction> {
    if doc["doctype"] != DOCTYPE || doc["docstatus"] != 1 {
        return None;
    }
    let response = client.call_desk_document_method(doc, "check_journal_and_reversal", &Value::Null).ok()?;
    let status = response.get("message")?.as_object()?;
    if !status.get("journals_posted").is_some_and(frappe_js_truthy) {
        Some(JournalAction::Create)
    } else if !status.get("reversals_posted").is_some_and(frappe_js_truthy) {
        Some(JournalAction::Reverse)
    } else {
        None
    }
}

pub(crate) fn edit_header(
    app: &AppWindow,
    state: &mut PilotState,
    key: &str,
    fieldtype: &str,
    text: &str,
) -> bool {
    if key != "rounding_loss_allowance"
        || !state.frappe_current_document_payload.as_ref().is_some_and(|doc| doc["doctype"] == DOCTYPE)
    {
        return false;
    }
    if edit_frappe_form_field(app, state, key, fieldtype, text) {
        if let Some(message) = state.frappe_current_document_payload.as_ref().and_then(rounding_loss_error) {
            show_message(app, &message);
        }
    }
    true
}

pub(in crate::frappe_core) fn rounding_loss_error(doc: &Value) -> Option<String> {
    if doc["doctype"] != DOCTYPE {
        return None;
    }
    let allowance = number(&doc["rounding_loss_allowance"]);
    (!(allowance >= 0.0 && allowance < 1.0)).then(|| ROUNDING_LOSS_ERROR.to_owned())
}

pub(in crate::frappe_core) fn handles(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == DOCTYPE && table == "accounts" && matches!(field, "account" | "party" | "new_exchange_rate")
}

pub(in crate::frappe_core) fn refresh_total(doc: &mut Value, settings: &TransactionSettings<'_>) {
    let precision = settings.precision(doc);
    refresh_total_with_precision(doc, &precision);
}

fn refresh_total_with_precision(doc: &mut Value, precision: &TransactionPrecision<'_>) {
    let Some(rows) = doc["accounts"].as_array().filter(|rows| !rows.is_empty()) else { return };
    let total: f64 = rows.iter()
        .map(|row| rounded_field(number(&row["gain_loss"]), "gain_loss", row, precision))
        .sum();
    doc["total_gain_loss"] = json!(rounded_field(total, "total_gain_loss", doc, precision));
}

fn recalculate_new_rate(doc: &mut Value, index: usize, settings: &TransactionSettings<'_>) {
    let precision = settings.precision(doc);
    let Some(row) = doc["accounts"].get(index) else { return };
    let new_balance = rounded_field(
        number(&row["new_exchange_rate"]) * number(&row["balance_in_account_currency"]),
        "new_balance_in_base_currency",
        row,
        &precision,
    );
    let gain_loss = new_balance - number(&row["balance_in_base_currency"]);
    let Some(row) = doc["accounts"].get_mut(index) else { return };
    row["new_balance_in_base_currency"] = json!(new_balance);
    row["gain_loss"] = json!(gain_loss);
    refresh_total_with_precision(doc, &precision);
}

pub(in crate::frappe_core) fn apply_server_totals(
    doc: &mut Value,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    if let Some(error) = rounding_loss_error(doc) {
        return Err(error);
    }
    let precision = settings.precision(doc);
    let mut row_gain_loss = Vec::new();
    if let Some(rows) = doc["accounts"].as_array() {
        for (index, row) in rows.iter().enumerate() {
            if !frappe_js_truthy(&row["zero_balance"]) {
                let gain_loss = rounded_field(
                    number(&row["new_balance_in_base_currency"]),
                    "new_balance_in_base_currency",
                    row,
                    &precision,
                ) - rounded_field(
                    number(&row["balance_in_base_currency"]),
                    "balance_in_base_currency",
                    row,
                    &precision,
                );
                row_gain_loss.push((index, gain_loss));
            }
        }
    }
    for (index, gain_loss) in row_gain_loss {
        doc["accounts"][index]["gain_loss"] = json!(gain_loss);
    }
    let mut booked = 0.0;
    let mut unbooked = 0.0;
    let mut total = 0.0;
    if let Some(rows) = doc["accounts"].as_array() {
        for row in rows {
            let gain_loss = rounded_field(number(&row["gain_loss"]), "gain_loss", row, &precision);
            if frappe_js_truthy(&row["zero_balance"]) {
                booked += gain_loss;
            } else {
                unbooked += gain_loss;
            }
            total += gain_loss;
        }
    }
    doc["gain_loss_booked"] = json!(booked);
    doc["gain_loss_unbooked"] = json!(unbooked);
    doc["total_gain_loss"] = json!(rounded_field(total, "total_gain_loss", doc, &precision));
    Ok(())
}

pub(in crate::frappe_core) fn edit_row(
    client: &ErpClient,
    doc: &mut Value,
    index: usize,
    field: &str,
    settings: &TransactionSettings<'_>,
) -> Result<(), String> {
    if field == "new_exchange_rate" {
        recalculate_new_rate(doc, index, settings);
        return Ok(());
    }
    if !matches!(field, "account" | "party") {
        return Ok(());
    }
    let Some(row) = doc["accounts"].get(index).cloned() else { return Ok(()) };
    let account_selected = frappe_js_truthy(&row["account"]);
    let should_fetch = account_selected && (field == "account" || frappe_js_truthy(&row["party"]));
    if !should_fetch {
        return Ok(());
    }
    if !frappe_js_truthy(&doc["company"]) || !frappe_js_truthy(&doc["posting_date"]) {
        return Err("Please select Company and Posting Date to getting entries".into());
    }
    let args = json!({
        "account": row["account"],
        "company": doc["company"],
        "posting_date": doc["posting_date"],
        "party_type": row["party_type"],
        "party": row["party"],
        "rounding_loss_allowance": doc["rounding_loss_allowance"],
    });
    let mut details = retry_when_busy(|| client.post_method(ACCOUNT_DETAILS, &args))
        .map_err(|error| friendly_message(error.as_ref()))?;
    if let (Some(fields), Some(row)) = (details.as_object_mut(), doc["accounts"].get_mut(index)) {
        if let Some(row) = row.as_object_mut() {
            row.append(fields);
        }
    }
    refresh_total(doc, settings);
    Ok(())
}

fn replace_accounts(
    doc: &mut Value,
    entries: &Value,
    child_meta: Option<&Value>,
    settings: &TransactionSettings<'_>,
) {
    doc["accounts"] = json!([]);
    if let Some(entries) = entries.as_array() {
        for entry in entries {
            let index = add_child_row(doc, "accounts", CHILD_DOCTYPE, child_meta);
            if let (Some(row), Some(values)) = (doc["accounts"].get_mut(index), entry.as_object()) {
                for (key, value) in values {
                    if !matches!(key.as_str(), "idx" | "name") {
                        row[key] = value.clone();
                    }
                }
            }
        }
    }
    refresh_total(doc, settings);
}

fn server_messages(result: &Value) -> Vec<String> {
    result["_server_messages"].as_str()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .into_iter().flatten()
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok()?.get("message")?.as_str().map(str::to_owned))
        .collect()
}

pub(super) fn show_message(app: &AppWindow, message: &str) {
    app.set_frappe_message_title("Message".into());
    app.set_frappe_message_text(message.into());
    app.set_frappe_message_open(true);
}

fn get_entries(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.clone()
        .filter(|doc| doc["doctype"] == DOCTYPE && doc["docstatus"] == 0) else { return };
    let Some(client) = state.erp_client.clone() else { return };
    let original = doc.clone();
    spawn_form_operation(app, desk, move || {
        client.call_desk_document_method(&doc, "get_accounts_data", &Value::Null)
            .map_err(|error| friendly_message(error.as_ref()))
    }, move |app, state, _, result: Result<Value, String>| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok(result) => {
                let mut doc = original.clone();
                {
                    let metadata = state.frappe_metadata.get(DOCTYPE).cloned();
                    let child_meta = metadata.as_ref()
                        .and_then(|metadata| super::frappe_root_meta(metadata, CHILD_DOCTYPE));
                    let settings = TransactionSettings {
                        defaults: &state.sysdefaults,
                        boot: state.frappe_boot.as_ref(),
                        metadata: metadata.as_ref(),
                    };
                    replace_accounts(&mut doc, &result["message"], child_meta.as_ref(), &settings);
                }
                state.frappe_current_document_payload = Some(doc);
                state.frappe_form_dirty = true;
                app.set_frappe_form_dirty(true);
                app.set_frappe_primary_action_text("Save".into());
                repaint_frappe_form(app, state);
                let messages = server_messages(&result);
                if !messages.is_empty() {
                    show_message(app, &messages.iter().map(|message| frappe_html_description_text(message)).collect::<Vec<_>>().join("\n"));
                }
            }
            Err(error) => show_message(app, &error),
        }
    });
}

pub(super) fn invoke(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, label: &str) -> bool {
    if label == "get_entries" {
        get_entries(app, state, desk);
        return true;
    }
    let Some(action) = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.revaluation_action)
        .filter(|action| action.label() == label) else { return false };
    let Some(doc) = state.frappe_current_document_payload.clone()
        .filter(|doc| doc["doctype"] == DOCTYPE && doc["docstatus"] == 1) else { return false };
    let Some(client) = state.erp_client.clone() else { return true };
    spawn_form_write(app, desk, move || {
        let result = client.call_desk_document_method(&doc, action.method(), &Value::Null)
            .map_err(|error| friendly_message(error.as_ref()))?;
        Ok(((DOCTYPE.to_owned(), doc["name"].as_str().unwrap_or_default().to_owned()), result))
    }, move |app, _, _, result| match result {
        Ok(result) => show_result(app, action, &result),
        Err(error) => show_alert(error, "red"),
    });
    true
}

fn show_result(app: &AppWindow, action: JournalAction, result: &Value) {
    let messages = server_messages(result);
    let names: Vec<Value> = match action {
        JournalAction::Create => ["zero_balance_jv", "revaluation_jv"].into_iter()
            .filter_map(|field| result["message"][field].as_str().filter(|name| !name.is_empty()).map(|name| json!(name)))
            .collect(),
        JournalAction::Reverse => messages.iter().flat_map(|message| message.split("<a href=\"").skip(1))
            .filter_map(|anchor| {
                let (url, link) = anchor.split_once("\">")?;
                let (name, _) = link.split_once("</a>")?;
                (url.contains("/journal-entry/") && !name.is_empty()).then(|| json!(frappe_decode_html_entities(name)))
            }).collect(),
    };
    let created = page_head::show_created_orders(app, "Journal Entry", &names);
    let feedback = (created && action == JournalAction::Create).then(|| "Journal entries have been created".to_owned())
        .into_iter().chain(messages.iter().map(|message| frappe_html_description_text(message)))
        .collect::<Vec<_>>().join("\n");
    if created {
        app.set_frappe_message_text(feedback.into());
    } else if !feedback.is_empty() {
        show_alert(feedback, "green");
    }
}
