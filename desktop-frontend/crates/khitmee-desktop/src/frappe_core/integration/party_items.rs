use super::*;
use crate::frappe_core::form::frappe_truthy;
use crate::frappe_write::state::{DialogFieldSpec, QuickEntryState};
use serde_json::{json, Value};

const RULE: &str = "Party Specific Item";
const RULES: &str = "erpnext.selling.doctype.party_specific_item.party_specific_item.get_party_specific_items";
const PAGE_SIZE: usize = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::frappe_core) struct RuleList {
    pub query: String,
    extra_pages: usize,
}

impl RuleList {
    pub(in crate::frappe_core) fn search_visible(&self, row_count: usize) -> bool {
        row_count > PAGE_SIZE || !self.query.is_empty()
    }

    pub(in crate::frappe_core) fn page<'a>(&self, rows: &'a [Value]) -> (Vec<&'a Value>, usize) {
        let term = self.query.trim().to_lowercase();
        let mut visible = Vec::new();
        let mut total = 0;
        let limit = (1 + self.extra_pages) * PAGE_SIZE;
        for row in rows {
            if term.is_empty() || row.as_object().into_iter().flat_map(|row| row.values()).any(|value| {
                !value.is_null() && crate::frappe_report::format::value_to_text(value).to_lowercase().contains(&term)
            }) {
                total += 1;
                if visible.len() < limit {
                    visible.push(row);
                }
            }
        }
        (visible, total)
    }
}

pub(super) fn search_rules(app: &AppWindow, state: &mut PilotState, query: &str) {
    if party(state).is_none() || !allowed(state, "can_read") {
        return;
    }
    let count = rules(state).len();
    if let Some(extras) = state.desk_loads.form_extras.as_mut().filter(|extras| extras.party_rule_list.search_visible(count)) {
        extras.party_rule_list = RuleList { query: query.into(), ..Default::default() };
        super::super::form::render_frappe_form(app, state, true);
    }
}
pub(super) const ITEM_QUERY: &str = "erpnext.selling.doctype.party_specific_item.party_specific_item.party_item_query";

fn party(state: &PilotState) -> Option<(&str, &str)> {
    let doctype = active_frappe_doctype(state);
    let name = state.frappe_current_document.as_str();
    (matches!(doctype, "Customer" | "Supplier") && !name.is_empty()).then_some((doctype, name))
}

pub(super) fn prompt_open(desk: &FullDeskControllers) -> bool {
    let prompt = &desk.write.state.quick_entry;
    prompt.open && prompt.doctype == RULE && !prompt.title.is_empty()
}

fn allowed(state: &PilotState, action: &str) -> bool {
    frappe_boot_user_can(state.frappe_boot.as_ref(), action, RULE)
}

pub(super) fn rules(state: &PilotState) -> &[Value] {
    state.desk_loads.form_extras.as_ref().and_then(|extras| extras.party_specific_items.as_ref())
        .and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

fn rule<'a>(state: &'a PilotState, name: &str) -> Option<&'a Value> {
    rules(state).iter().find(|rule| rule["name"] == name)
}

pub(super) fn panel_action(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, target: &str, action: &str,
) -> bool {
    let Some((doctype, name)) = party(state) else { return false };
    if let Some(item) = action.strip_prefix("orders:") {
        let orders = if doctype == "Customer" { "Sales Order" } else { "Purchase Order" };
        if target == orders {
            let filters = vec![json!([target, doctype.to_ascii_lowercase(), "=", name]),
                json!([target, "item_code", "=", item]), json!([target, "docstatus", "=", 1])];
            open_filtered_list(app, state, desk, target, filters);
            return true;
        }
    }
    if target != RULE {
        return false;
    }
    if action == "more" && allowed(state, "can_read") {
        let more = state.desk_loads.form_extras.as_ref().is_some_and(|extras| {
            let (rows, total) = extras.party_rule_list.page(rules(state));
            rows.len() < total
        });
        if more {
            state.desk_loads.form_extras.as_mut().unwrap().party_rule_list.extra_pages += 1;
            super::super::form::render_frappe_form(app, state, true);
        }
    } else if action == "party" && allowed(state, "can_create") && !desk.write.state.quick_entry.open {
        open_prompt(app, state, desk, doctype);
    } else if let Some(name) = action.strip_prefix("remove:").filter(|_| allowed(state, "can_delete")) {
        if let Some(rule) = rule(state, name).filter(|rule| !frappe_truthy(rule.get("party"))) {
            desk.write.request_confirm(ConfirmActionKind::Delete, RULE, name);
            let label = rule["item_name"].as_str().or_else(|| rule["based_on_value"].as_str()).unwrap_or(name);
            desk.write.state.confirm_dialog.message = format!("Remove {label} from {doctype} Specific Items?");
            sync_write_dialogs_to_ui(app, desk);
        }
    } else if let Some(rule) = action.strip_prefix("show:").and_then(|name| rule(state, name)) {
        let value = &rule["based_on_value"];
        let filter = match rule["restrict_based_on"].as_str() {
            Some("Brand") => json!(["Item", "brand", "=", value]),
            Some("Item Group") => json!(["Item", "item_group", "descendants of (inclusive)", value]),
            _ => return true,
        };
        open_filtered_list(app, state, desk, "Item", vec![filter, json!(["Item", "disabled", "=", 0])]);
    }
    true
}

fn open_prompt(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, doctype: &str) {
    let field = |key: &str, label: &str, fieldtype: &str, value: &str, options: &str| DialogFieldSpec {
        key:key.into(), label:label.into(), fieldtype:fieldtype.into(), value:value.into(),
        options:options.into(), required:true, checked:false, read_only:false, description:String::new(),
    };
    desk.write.state.quick_entry = QuickEntryState {
        open: true, doctype: RULE.into(), title: format!("Add {doctype} Specific Item"),
        primary_action: "Add".into(), draft_doc: json!({"restrict_based_on":"Item"}),
        error_message: if rules(state).is_empty() {
            "Adding the first restriction limits this party to matching items.".into()
        } else { String::new() },
        fields: vec![
            field("restrict_based_on", "Based On", "Select", "Item", "Item\nItem Group\nBrand"),
            field("based_on_value", "Item", "Link", "", "Item"),
        ],
        ..Default::default()
    };
    sync_write_dialogs_to_ui(app, desk);
}

pub(super) fn edited(desk: &mut FullDeskControllers, key: &str) {
    if prompt_open(desk) && key == "restrict_based_on" {
        let prompt = &mut desk.write.state.quick_entry;
        let basis = prompt.draft_doc[key].as_str().unwrap_or("Item").to_owned();
        prompt.update_field("based_on_value", "");
        if let Some(field) = prompt.fields.iter_mut().find(|field| field.key == "based_on_value") {
            field.options.clone_from(&basis);
            field.label = basis;
        }
    }
}

pub(super) fn search_filters(state: &PilotState, desk: &FullDeskControllers, key: &str, target: &str) -> Option<Value> {
    let (doctype, name) = party(state)?;
    (prompt_open(desk) && key == "based_on_value" && target == "Item")
        .then(|| json!({"party_type":doctype, "party":name}))
}

pub(super) fn submit(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) -> bool {
    if !prompt_open(desk) { return false }
    let Some((doctype, name)) = party(state) else { return true };
    let prompt = &mut desk.write.state.quick_entry;
    if prompt.busy || app.get_frappe_form_busy() { return true }
    let basis = prompt.draft_doc["restrict_based_on"].as_str().unwrap_or_default();
    let value = prompt.draft_doc["based_on_value"].as_str().unwrap_or_default();
    if value.trim().is_empty() || !matches!(basis, "Item" | "Item Group" | "Brand") {
        prompt.error_message = "Select an item, item group, or brand.".into();
        sync_write_dialogs_to_ui(app, desk);
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return true };
    let args = json!({"doc":{"doctype":RULE, "party_type":doctype, "party":name,
        "restrict_based_on":basis, "based_on_value":value}});
    let context = json!({"party_type":doctype, "party":name});
    if spawn_form_operation(app, desk, move || {
        client.post_method("frappe.client.insert", &args).map(|_| client.post_method(RULES, &context))
    }, |app, state, desk, result| {
        desk.write.state.quick_entry.busy = false;
        match result {
            Ok(rows) => {
                desk.write.state.quick_entry.close();
                refresh(app, state, rows, "Item restriction added.");
            }
            Err(error) => desk.write.state.quick_entry.error_message = friendly_message(error.as_ref()),
        }
        sync_write_dialogs_to_ui(app, desk);
    }) {
        desk.write.state.quick_entry.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}

pub(super) fn remove(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) -> bool {
    let Some((doctype, party)) = party(state) else { return false };
    let confirm = &desk.write.state.confirm_dialog;
    if confirm.doctype != RULE || confirm.kind != Some(ConfirmActionKind::Delete) { return false }
    let name = confirm.docname.clone();
    if !allowed(state, "can_delete") || rule(state, &name).is_none_or(|row| frappe_truthy(row.get("party"))) {
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return true };
    let context = json!({"party_type":doctype, "party":party});
    if spawn_form_operation(app, desk, move || {
        client.delete_document(RULE, &name).map(|_| client.post_method(RULES, &context))
    }, |app, state, desk, result| {
        desk.write.state.confirm_dialog.close();
        sync_write_dialogs_to_ui(app, desk);
        match result {
            Ok(rows) => refresh(app, state, rows, "Item restriction removed."),
            Err(error) => show_alert(friendly_message(error.as_ref()), "red"),
        }
    }) {
        desk.write.state.confirm_dialog.busy = true;
        sync_write_dialogs_to_ui(app, desk);
    }
    true
}

fn refresh(app: &AppWindow, state: &mut PilotState, rows: khitmee_erp::ErpResult<Value>, success: &str) {
    match rows {
        Ok(rows) => {
            let extras = state.desk_loads.form_extras.get_or_insert_with(Default::default);
            extras.party_specific_items = Some(rows);
            extras.party_rule_list.extra_pages = 0;
            repaint_frappe_form(app, state);
            show_alert(success, "green");
        }
        Err(error) => show_alert(format!("The restriction changed. Refresh the form to see the latest rules. {}", friendly_message(error.as_ref())), "orange"),
    }
}

#[cfg(test)]
#[path = "party_item_tests.rs"]
mod tests;
