use super::*;
use crate::frappe_report::export::ExportOutcome;
use crate::frappe_write::child_table::{add_child_row, update_child_row_field};
use crate::runtime::services::alerts::show_alert;
use khitmee_erp::write_path::{extract_doctype_meta, value_is_truthy};
use serde_json::Value;

fn grid_fields(state: &PilotState, key: &str) -> Option<(Value, Value)> {
    let doctype = active_frappe_doctype(state);
    let payload = state.frappe_metadata.get(doctype)?;
    let parent = extract_doctype_meta(payload, doctype)?;
    let table = frappe_fields(&parent).iter().find(|field|
        field["fieldname"].as_str() == Some(key)
            && matches!(field["fieldtype"].as_str(), Some("Table" | "Table MultiSelect"))
    )?.clone();
    let child = extract_doctype_meta(payload, table["options"].as_str()?)?;
    Some((table, child))
}

fn grid_read_only(app: &AppWindow, doc: &Value, table: &Value) -> bool {
    app.get_frappe_form_busy()
        || !app.get_frappe_show_primary_action()
        || doc["docstatus"].as_i64().unwrap_or(0) != 0
        || value_is_truthy(table.get("read_only"))
}

pub(super) fn bind_grid(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    app.on_frappe_grid_add({
        let app = app.as_weak();
        let state = state.clone();
        move |key| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
            if grid_read_only(&app, doc, &table) || value_is_truthy(table.get("cannot_add_rows")) {
                return;
            }
            add_child_row(doc, key.as_str(), table["options"].as_str().unwrap_or_default(), Some(&child));
            state.frappe_form_dirty = true;
            let name = state.frappe_current_document.clone();
            refresh_frappe_form(&app, &mut state, &name);
        }
    });
    app.on_frappe_grid_open({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, row| {
            let app = app.unwrap();
            let Ok(row) = usize::try_from(row) else { return };
            let state = state.borrow();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
            let mut desk = desk.borrow_mut();
            desk.write.open_child_row_modal(
                doc,
                key.as_str(),
                table["label"].as_str().unwrap_or(key.as_str()),
                table["options"].as_str().unwrap_or_default(),
                row,
                Some(&child),
                grid_read_only(&app, doc, &table),
            );
            sync_write_dialogs_to_ui(&app, &desk);
        }
    });
    app.on_frappe_grid_edit({
        let app = app.as_weak();
        let state = state.clone();
        move |key, row, field, value| {
            let app = app.unwrap();
            let Ok(row) = usize::try_from(row) else { return };
            let mut state = state.borrow_mut();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return };
            let fields = frappe_fields(&child);
            let Some(definition) = fields.iter().find(|definition|
                definition["fieldname"].as_str() == Some(field.as_str())
            ) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
            if grid_read_only(&app, doc, &table) || value_is_truthy(definition.get("read_only")) {
                return;
            }
            if update_child_row_field(doc, key.as_str(), row, field.as_str(), value.as_str(),
                definition["fieldtype"].as_str().unwrap_or_default()) {
                state.frappe_form_dirty = true;
                app.set_frappe_form_dirty(true);
                app.set_frappe_primary_action_text("Save".into());
            }
        }
    });
}

fn active_session(
    generation: u64,
) -> Option<(Rc<RefCell<PilotState>>, Rc<RefCell<FullDeskControllers>>)> {
    let (state, desk) = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone())?;
    let current = desk.borrow().login_generation.is_current(generation);
    current.then_some((state, desk))
}

pub(super) fn start_link_search(
    app: &AppWindow,
    desk: &mut FullDeskControllers,
    client: ErpClient,
    key: &str,
    label: &str,
    target: &str,
    query: &str,
    reference: String,
) {
    if target.is_empty() {
        return;
    }
    let popup = &mut desk.write.state.link_popup;
    popup.open_for(key, label, target, query);
    let generation = popup.generation;
    let session = desk.login_generation.current();
    let view = desk.view_generation.current();
    let target = target.to_owned();
    let query = query.to_owned();
    app.set_link_popup_allow_create(false);
    sync_write_dialogs_to_ui(app, desk);
    spawn_erp(
        app.as_weak(),
        move || khitmee_erp::views::retry_when_busy(|| {
            client.search_link(&target, &query, Some(&reference), None, 20)
        }).map_err(|err| friendly_message(err.as_ref())),
        move |app, result| {
            let Some((state, desk)) = active_session(session) else { return };
            let mut desk = desk.borrow_mut();
            if !desk.view_generation.is_current(view)
                || !desk.write.state.link_popup.open
                || desk.write.state.link_popup.generation != generation
            {
                return;
            }
            let options = result.unwrap_or_else(|error| {
                show_alert(error, "red");
                Vec::new()
            });
            desk.write.state.link_popup.set_results(options);
            app.set_link_popup_allow_create(!desk.write.state.quick_entry.open
                && frappe_boot_user_can(state.borrow().frappe_boot.as_ref(), "can_create",
                    &desk.write.state.link_popup.target_doctype));
            sync_write_dialogs_to_ui(&app, &desk);
        },
    );
}

pub(super) fn start_quick_entry(app: &AppWindow, desk: &mut FullDeskControllers) {
    let dialog = &desk.write.state.quick_entry;
    if !dialog.open || dialog.busy {
        return;
    }
    let Some(client) = desk.workspace.client().cloned() else {
        return;
    };
    let mut writer = desk.write.clone();
    let doctype = dialog.doctype.clone();
    let link_source = dialog.link_source.clone();
    let route = desk.router.current().clone();
    let session = desk.login_generation.current();
    desk.write.state.quick_entry.busy = true;
    sync_write_dialogs_to_ui(app, desk);
    spawn_erp(
        app.as_weak(),
        move || {
            let result = writer.save_quick_entry(&client);
            (result, writer)
        },
        move |app, (result, writer)| {
            let Some((state, desk)) = active_session(session) else {
                return;
            };
            let mut desk = desk.borrow_mut();
            let name = match result {
                Ok(saved) => {
                    show_alert("Saved", "green");
                    saved["name"].as_str().unwrap_or_default().to_owned()
                }
                Err(err) => {
                    show_alert(err, "red");
                    String::new()
                }
            };
            if !desk.write.state.quick_entry.busy || desk.write.state.quick_entry.doctype != doctype
            {
                return;
            }
            desk.write.state.quick_entry = writer.state.quick_entry;
            if desk.router.current() == &route {
                if !name.is_empty() {
                    let mut state = state.borrow_mut();
                    if let Some(key) = link_source {
                        edit_frappe_form_field(&app, &mut state, &key, "Link", &name);
                        let document = state.frappe_current_document.clone();
                        refresh_frappe_form(&app, &mut state, &document);
                    } else {
                        dispatch_navigation_target(&app, &mut state, &mut desk,
                            WorkspaceNavigationTarget::DocumentForm { doctype, name });
                    }
                }
            }
            sync_write_dialogs_to_ui(&app, &desk);
        },
    );
}

pub(super) fn open_new_form(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: String,
    draft: Option<Value>,
) {
    navigate_route(app, state, desk, Route::NewForm { doctype: doctype.clone() });
    state.frappe_current_document.clear();
    state.frappe_current_document_payload = Some(draft.unwrap_or_else(|| {
        serde_json::json!({"doctype": doctype, "docstatus": 0})
    }));
    state.frappe_active_tab = 0;
    state.frappe_form_dirty = true;
    refresh_frappe_form(app, state, "");
}

pub(crate) fn open_entry(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: String,
    link_source: Option<String>,
) {
    if desk.write.state.quick_entry.open {
        return;
    }
    if let Some(metadata) = state.frappe_metadata.get(&doctype) {
        finish_open_entry(app, state, desk, doctype, metadata.clone(), link_source);
        return;
    }
    let Some(client) = active_client(state, desk) else { return };
    let session = desk.login_generation.current();
    let view = desk.view_generation.current();
    let target = doctype.clone();
    spawn_erp(app.as_weak(), move || {
        khitmee_erp::views::retry_when_busy(|| client.doctype_metadata(&target))
            .map_err(|err| friendly_message(err.as_ref()))
    }, move |app, result| {
        let Some((state, desk)) = active_session(session) else { return };
        let mut desk = desk.borrow_mut();
        if !desk.view_generation.is_current(view) || desk.write.state.quick_entry.open {
            return;
        }
        match result {
            Ok(metadata) => finish_open_entry(&app, &mut state.borrow_mut(), &mut desk,
                doctype, metadata, link_source),
            Err(error) => show_alert(error, "red"),
        }
    });
}

fn finish_open_entry(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: String,
    metadata: Value,
    link_source: Option<String>,
) {
    let meta = extract_doctype_meta(&metadata, &doctype);
    state.frappe_metadata.insert(doctype.clone(), metadata);
    if meta.as_ref().is_some_and(|meta| desk.write.try_open_quick_entry(&doctype, meta)) {
        desk.write.state.quick_entry.link_source = link_source;
        sync_write_dialogs_to_ui(app, desk);
    } else {
        open_new_form(app, state, desk, doctype, None);
    }
}

pub(super) fn show_export_outcome(result: Result<ExportOutcome, String>) {
    match result {
        Ok(export) => show_alert(format!("Saved to {}", export.path.display()), "green"),
        Err(err) => show_alert(err, "red"),
    }
}

pub(super) fn start_print(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &FullDeskControllers,
    save_pdf: bool,
) {
    let Some(client) = active_client(state, desk) else {
        return;
    };
    let original = desk.views.print_preview.clone();
    let mut preview = original.clone();
    let route = desk.router.current().clone();
    let session = desk.login_generation.current();
    spawn_erp(
        app.as_weak(),
        move || {
            let outcome = if save_pdf {
                preview.save_pdf_to(&client, None).map(|_| ())
            } else {
                preview.print_to_windows_printer(&client, None).map(|_| ())
            };
            (outcome, preview)
        },
        move |app, (outcome, preview)| {
            let Some((_, desk)) = active_session(session) else {
                return;
            };
            match outcome {
                Ok(()) => show_alert(preview.status_message.clone(), "green"),
                Err(err) => show_alert(err, "red"),
            }
            let mut desk = desk.borrow_mut();
            if desk.router.current() == &route && desk.views.print_preview == original {
                desk.views.print_preview = preview;
                sync_views_to_ui(&app, &desk);
            }
        },
    );
}
