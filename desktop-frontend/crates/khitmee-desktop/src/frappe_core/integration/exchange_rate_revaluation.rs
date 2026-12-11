use super::{friendly_message, page_head, show_alert, spawn_form_write, AppWindow, ErpClient, FullDeskControllers, PilotState};
use crate::frappe_core::{boot::frappe_normalize_html_inline, list::frappe_js_truthy};
use serde_json::{json, Value};

const DOCTYPE: &str = "Exchange Rate Revaluation";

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

pub(super) fn invoke(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, label: &str) -> bool {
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
    let messages: Vec<String> = result["_server_messages"].as_str()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .into_iter().flatten()
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok()?.get("message")?.as_str().map(str::to_owned))
        .collect();
    let names: Vec<Value> = match action {
        JournalAction::Create => ["zero_balance_jv", "revaluation_jv"].into_iter()
            .filter_map(|field| result["message"][field].as_str().filter(|name| !name.is_empty()).map(|name| json!(name)))
            .collect(),
        JournalAction::Reverse => messages.iter().flat_map(|message| message.split("<a href=\"").skip(1))
            .filter_map(|anchor| {
                let (url, link) = anchor.split_once("\">")?;
                let (name, _) = link.split_once("</a>")?;
                (url.contains("/journal-entry/") && !name.is_empty()).then(|| json!(frappe_normalize_html_inline(name)))
            }).collect(),
    };
    let created = page_head::show_created_orders(app, "Journal Entry", &names);
    if created && action == JournalAction::Create {
        app.set_frappe_message_text("Journal entries have been created".into());
    } else if !messages.is_empty() {
        let feedback = messages.iter().map(|message| frappe_normalize_html_inline(message)).collect::<Vec<_>>().join("\n");
        if created {
            app.set_frappe_message_text(feedback.into());
        } else {
            show_alert(feedback, "green");
        }
    }
}
