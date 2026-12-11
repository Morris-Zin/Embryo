use super::*;
use crate::frappe_core::form::{frappe_truthy, save_frappe_form};
use crate::frappe_core::transaction_totals::TransactionSettings;
use crate::frappe_write::child_table::add_child_row;
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState};
use serde_json::{Value, json};

const DOCTYPE: &str = "Journal Entry";
const CHILD: &str = "Journal Entry Account";
pub(in crate::frappe_core) const QUICK: &str = "Quick Entry";
pub(in crate::frappe_core) const REVERSE: &str = "Reverse Journal Entry";
pub(in crate::frappe_core) const INTERCOMPANY: &str = "Create Inter Company Journal Entry";
const QUICK_DIALOG: &str = "Quick Journal Entry";
const COMPANY_DIALOG: &str = "Select Company";
const REVERSE_METHOD: &str = "erpnext.accounts.doctype.journal_entry.journal_entry.make_reverse_journal_entry";
const INTERCOMPANY_METHOD: &str = "erpnext.accounts.doctype.journal_entry.journal_entry.make_inter_company_journal_entry";

pub(in crate::frappe_core) fn quick_available(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && frappe_truthy(doc.get("__islocal"))
}

pub(in crate::frappe_core) fn reverse_available(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && doc["docstatus"] == 1 && !frappe_truthy(doc.get("reversal_of"))
}

pub(in crate::frappe_core) fn intercompany_available(doc: &Value) -> bool {
    doc["doctype"] == DOCTYPE && doc["docstatus"] == 1 && doc["voucher_type"] == "Inter Company Journal Entry"
        && !frappe_truthy(doc.get("inter_company_journal_entry_reference"))
}

pub(in crate::frappe_core) fn reversal_field_locked(doc: &Value, key: &str) -> bool {
    doc["doctype"] == DOCTYPE && doc["docstatus"] == 0 && frappe_truthy(doc.get("reversal_of"))
        && !matches!(key, "posting_date" | "custom_remark" | "remark")
}

pub(super) fn account_filters(doc: &Value, currency: &Value) -> Value {
    let mut filters = json!({"company":doc["company"],"is_group":0});
    if !frappe_truthy(doc.get("multi_currency")) {
        filters["account_currency"] = json!(["in",[currency, null]]);
    }
    filters
}

pub(super) fn link_options(state: &PilotState, prompt: &QuickEntryState, key: &str) -> Option<Value> {
    let doc = state.frappe_current_document_payload.as_ref()?;
    match (prompt.doctype.as_str(), key) {
        (QUICK_DIALOG, "debit_account" | "credit_account") => {
            let currency = crate::frappe_core::boot::frappe_company_currency(state.frappe_boot.as_ref(), doc);
            Some(json!({"filters":account_filters(doc, &json!(currency))}))
        }
        (COMPANY_DIALOG, "company") => Some(json!({"filters":[["Company","name","!=",doc["company"]]]})),
        _ => None,
    }
}

fn field(key: &str, label: &str, fieldtype: &str, options: &str, value: &str) -> DialogFieldSpec {
    DialogFieldSpec {
        key: key.into(), label: label.into(), value: value.into(), fieldtype: fieldtype.into(),
        options: options.into(), required: key != "remark", checked: false, read_only: false, description: String::new(),
    }
}

pub(super) fn invoke(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, action: &str) -> bool {
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return false };
    if action == REVERSE && reverse_available(doc) {
        if state.frappe_form_dirty {
            show_alert("You have unsaved changes in this form. Please save before you continue.", "orange");
        } else {
            let args = page_head::mapped_doc_args(REVERSE_METHOD, &state.frappe_current_document, &page_head::selected_children(app, doc));
            page_head::fetch_draft(app, state, desk, DOCTYPE, page_head::MAPPED_DOC, args);
        }
        return true;
    }
    let (title, primary_action, fields, draft_doc) = match action {
        QUICK if quick_available(doc) => {
            let series = state.frappe_metadata.get(DOCTYPE).and_then(|meta| frappe_root_meta(meta, DOCTYPE))
                .and_then(|meta| frappe_fields(&meta).iter().find(|field| field["fieldname"] == "naming_series").cloned())
                .unwrap_or(Value::Null);
            let options = series["options"].as_str().unwrap_or_default();
            let default = series["default"].as_str().filter(|value| !value.is_empty())
                .unwrap_or_else(|| options.lines().next().unwrap_or_default());
            let date = doc["posting_date"].as_str().unwrap_or_default();
            (QUICK_DIALOG, "Save", vec![
                field("debit", "Amount", "Currency", "", ""),
                field("debit_account", "Debit Account", "Link", "Account", ""),
                field("credit_account", "Credit Account", "Link", "Account", ""),
                field("posting_date", "Date", "Date", "", date),
                field("remark", "Remark", "Small Text", "", ""),
                field("naming_series", "Series", "Select", options, default),
            ], json!({"posting_date":date,"naming_series":default}))
        }
        INTERCOMPANY if intercompany_available(doc) =>
            (COMPANY_DIALOG, "Create", vec![field("company", "Company", "Link", "Company", "")], json!({})),
        _ => return false,
    };
    if !app.get_frappe_form_busy() && !desk.write.state.quick_entry.open {
        desk.write.state.quick_entry = QuickEntryState {
            doctype: title.into(), title: title.into(), primary_action: primary_action.into(),
            open: true, fields, draft_doc, ..Default::default()
        };
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) -> bool {
    let prompt = &mut desk.write.state.quick_entry;
    let quick = match prompt.doctype.as_str() {
        QUICK_DIALOG => true,
        COMPANY_DIALOG => false,
        _ => return false,
    };
    if !prompt.open || prompt.busy || app.get_frappe_form_busy() {
        return true;
    }
    let mut values = prompt.draft_doc.clone();
    if let Some(field) = prompt.fields.iter().find(|field| field.required && !frappe_truthy(values.get(&field.key))) {
        prompt.error_message = format!("{} is required.", field.label);
        sync_write_dialogs_to_ui(app, desk);
        return true;
    }
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return true };
    if quick && quick_available(doc) {
        if values["debit"].as_f64().is_none() {
            prompt.error_message = "Enter a valid amount.".into();
            sync_write_dialogs_to_ui(app, desk);
            return true;
        }
        if chrono::NaiveDate::parse_from_str(values["posting_date"].as_str().unwrap_or_default(), "%Y-%m-%d").is_err() {
            prompt.error_message = "Enter a valid posting date.".into();
            sync_write_dialogs_to_ui(app, desk);
            return true;
        }
        values["remark"] = json!(values["remark"].as_str().unwrap_or_default());
        let Some(client) = state.erp_client.clone() else { return true };
        let (mut doc, defaults, boot, metadata) = (doc.clone(), state.sysdefaults.clone(),
            state.frappe_boot.clone(), state.frappe_metadata.get(DOCTYPE).cloned());
        if spawn_form_operation(app, desk, move || {
            let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref() };
            prepare_quick_doc(&client, &mut doc, &values, &settings)?;
            Ok(doc)
        }, |app, state, desk, result: Result<Value, String>| {
            let prompt = &mut desk.write.state.quick_entry;
            match result {
                Ok(doc) => {
                    prompt.close();
                    state.frappe_current_document_payload = Some(doc);
                    state.frappe_form_dirty = true;
                    repaint_frappe_form(app, state);
                    save_frappe_form(app, state, desk);
                }
                Err(error) => {
                    prompt.busy = false;
                    prompt.error_message = error;
                }
            }
            sync_write_dialogs_to_ui(app, desk);
        }) {
            desk.write.state.quick_entry.busy = true;
            desk.write.dismiss_link_popup();
            sync_write_dialogs_to_ui(app, desk);
        }
    } else if !quick && intercompany_available(doc) {
        if values["company"] == doc["company"] {
            prompt.error_message = "Select a different company.".into();
            sync_write_dialogs_to_ui(app, desk);
            return true;
        }
        let args = json!({"name":doc["name"],"voucher_type":doc["voucher_type"],"company":values["company"]});
        prompt.close();
        desk.write.dismiss_link_popup();
        sync_write_dialogs_to_ui(app, desk);
        page_head::fetch_draft(app, state, desk, DOCTYPE, INTERCOMPANY_METHOD, args);
    }
    true
}

fn prepare_quick_doc(client: &ErpClient, doc: &mut Value, values: &Value, settings: &TransactionSettings<'_>) -> Result<(), String> {
    for key in ["posting_date", "naming_series", "remark"] {
        doc[key] = values[key].clone();
    }
    doc["custom_remark"] = json!(u8::from(frappe_truthy(values.get("remark"))));
    doc["accounts"] = json!([]);
    journal_entry::update_totals(doc, &settings.precision(doc));
    let child = settings.metadata.and_then(|meta| khitmee_erp::write_path::extract_doctype_meta(meta, CHILD));
    for (account, amount) in [("debit_account", "debit_in_account_currency"), ("credit_account", "credit_in_account_currency")] {
        let index = add_child_row(doc, "accounts", CHILD, child.as_ref());
        journal_entry::initialize_account(doc, index, settings.boot);
        doc["accounts"][index]["account"] = values[account].clone();
        journal_entry::edit_account(client, doc, index, "account", settings)?;
        doc["accounts"][index][amount] = values["debit"].clone();
        journal_entry::edit_account(client, doc, index, amount, settings)?;
    }
    Ok(())
}
