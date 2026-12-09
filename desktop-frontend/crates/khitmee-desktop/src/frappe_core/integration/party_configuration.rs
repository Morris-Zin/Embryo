use super::*;
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
pub(super) enum PartyRole { Customer, Supplier }

impl PartyRole {
    fn from_doctype(doctype: &str) -> Option<Self> {
        match doctype {
            "Customer" => Some(Self::Customer),
            "Supplier" => Some(Self::Supplier),
            _ => None,
        }
    }

    fn doctypes(self) -> (&'static str, &'static str) {
        match self {
            Self::Customer => ("Customer", "Supplier"),
            Self::Supplier => ("Supplier", "Customer"),
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Customer => "Link with Supplier",
            Self::Supplier => "Link with Customer",
        }
    }
}

pub(in crate::frappe_core) fn link_action(doctype: &str, boot: Option<&Value>) -> Option<&'static str> {
    let role = PartyRole::from_doctype(doctype)?;
    let enabled = &boot?["user"]["defaults"]["enable_common_party_accounting"];
    if khitmee_erp::write_path::value_is_truthy(Some(enabled.as_array().and_then(|values| values.first()).unwrap_or(enabled)))
        && frappe_boot_user_can(boot, "can_create", "Party Link")
    {
        Some(role.action())
    } else {
        None
    }
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, action: &str) {
    let doctype = active_frappe_doctype(state);
    if state.frappe_current_document.is_empty() || desk.write.state.quick_entry.open
        || link_action(doctype, state.frappe_boot.as_ref()) != Some(action)
    {
        return;
    }
    let Some(role) = PartyRole::from_doctype(doctype) else { return };
    let (_, secondary) = role.doctypes();
    desk.party_link_role = Some(role);
    desk.write.state.quick_entry = QuickEntryState {
        open: true, doctype: doctype.into(), title: format!("Select a {secondary}"),
        primary_action: "Create Link".into(), draft_doc: json!({}),
        fields: vec![DialogFieldSpec {
            key: secondary.to_ascii_lowercase(), label: secondary.into(), fieldtype: "Link".into(),
            options: secondary.into(), required: true, value: String::new(),
            checked: false, read_only: false, description: String::new(),
        }],
        ..Default::default()
    };
    sync_write_dialogs_to_ui(app, desk);
}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) -> bool {
    let Some(role) = desk.party_link_role else { return false };
    let prompt = &mut desk.write.state.quick_entry;
    if !prompt.open || prompt.busy || app.get_frappe_form_busy() {
        return true;
    }
    let (primary, secondary) = role.doctypes();
    let key = secondary.to_ascii_lowercase();
    let Some(secondary_party) = prompt.draft_doc[key].as_str().filter(|value| !value.trim().is_empty()) else {
        prompt.error_message = format!("{secondary} is required.");
        sync_write_dialogs_to_ui(app, desk);
        return true;
    };
    let Some(client) = state.erp_client.clone() else { return true };
    let args = json!({"primary_role":primary, "primary_party":state.frappe_current_document,
        "secondary_party":secondary_party});
    if spawn_form_operation(app, desk, move || {
        client.post_method("erpnext.accounts.doctype.party_link.party_link.create_party_link", &args)
            .map_err(|error| friendly_message(error.as_ref()))
    }, move |app, _, desk, result| {
        desk.party_link_role = None;
        desk.write.state.quick_entry.close();
        sync_write_dialogs_to_ui(app, desk);
        match result {
            Ok(_) => show_alert(format!("Successfully linked to {secondary}"), "green"),
            Err(error) => {
                app.set_frappe_message_title("Linking Failed".into());
                app.set_frappe_message_text(format!("Linking to {secondary} failed. {error}").into());
                app.set_frappe_message_open(true);
            }
        }
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}

#[cfg(test)]
#[path = "party_configuration_tests.rs"]
mod tests;
