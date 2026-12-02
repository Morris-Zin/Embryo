use super::*;
use crate::frappe_core::boot::frappe_root_meta;
use crate::frappe_report::export::ExportOutcome;
use crate::runtime::services::alerts::show_alert;
use serde_json::Value;

fn active_session(
    generation: u64,
) -> Option<(Rc<RefCell<PilotState>>, Rc<RefCell<FullDeskControllers>>)> {
    let (state, desk) = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone())?;
    let current = desk.borrow().login_generation.is_current(generation);
    current.then_some((state, desk))
}

pub(crate) fn start_primary_action(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
) {
    if app.get_frappe_save_in_flight() || desk.write.state.confirm_dialog.open {
        return;
    }
    let Some(document) = state.frappe_current_document_payload.clone() else {
        return;
    };
    let Some(client) = desk.workspace.client().cloned() else {
        show_alert("Sign in to save the document", "red");
        return;
    };
    let doctype = active_frappe_doctype(state).to_owned();
    let submittable = state
        .frappe_metadata
        .get(&doctype)
        .and_then(|payload| frappe_root_meta(payload, &doctype))
        .is_some_and(|meta| frappe_boolish(meta.get("is_submittable")));
    let status = document["docstatus"].as_i64().unwrap_or_default();
    if submittable && status == 1 {
        let name = document["name"].as_str().unwrap_or_default();
        desk.write
            .request_confirm(ConfirmActionKind::Cancel, &doctype, name);
        sync_write_dialogs_to_ui(app, desk);
        return;
    }

    let submit = submittable && !state.frappe_form_dirty && status == 0;
    let route = desk.router.current().clone();
    let is_new = matches!(route, Route::NewForm { .. });
    let session = desk.login_generation.current();
    let original = document.clone();
    app.set_frappe_save_in_flight(true);
    spawn_erp(
        app.as_weak(),
        move || {
            let result = if submit {
                client.submit_document(&document)
            } else if is_new {
                client.save_new_doc(&document)
            } else {
                client.save_document(&document)
            };
            result.map_err(|err| workspace_async_error(err.as_ref()))
        },
        move |app, result| {
            let Some((state, desk)) = active_session(session) else {
                return;
            };
            app.set_frappe_save_in_flight(false);
            let saved = match result {
                Ok(saved) => saved,
                Err(err) => {
                    show_alert(err.message, "red");
                    if err.session_expired {
                        force_session_expired(&app, &state, &desk);
                    }
                    return;
                }
            };
            show_alert(if submit { "Submitted" } else { "Saved" }, "green");
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if desk.router.current() != &route {
                return;
            }
            let name = saved["name"]
                .as_str()
                .or_else(|| saved["docs"][0]["name"].as_str())
                .unwrap_or(&state.frappe_current_document)
                .to_owned();
            if state.frappe_current_document_payload.as_ref() != Some(&original) {
                // Preserve edits made while the request was in flight. For a
                // new document, subsequent Save must update the assigned name.
                if is_new && !name.is_empty() {
                    if let Some(current) = state.frappe_current_document_payload.as_mut() {
                        current["name"] = name.clone().into();
                        if let Some(fields) = current.as_object_mut() {
                            fields.remove("__islocal");
                        }
                    }
                    navigate_route(&app, &mut state, &mut desk, Route::Form { doctype, name });
                }
                return;
            }
            state.frappe_form_dirty = false;
            state.frappe_current_document_payload = None;
            if is_new && !name.is_empty() {
                navigate_route(
                    &app,
                    &mut state,
                    &mut desk,
                    Route::Form {
                        doctype,
                        name: name.clone(),
                    },
                );
            }
            refresh_frappe_form(&app, &mut state, &name);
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
                desk.write.state.mode = writer.state.mode;
                desk.write.state.dirty = writer.state.dirty;
                if !name.is_empty() {
                    dispatch_navigation_target(
                        &app,
                        &mut state.borrow_mut(),
                        &mut desk,
                        WorkspaceNavigationTarget::DocumentForm { doctype, name },
                    );
                }
            }
            sync_write_dialogs_to_ui(&app, &desk);
        },
    );
}

pub(super) fn start_confirmed_action(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
    requested: &str,
) {
    let dialog = &desk.write.state.confirm_dialog;
    if !dialog.open || dialog.busy || dialog.kind != ConfirmActionKind::from_action_str(requested) {
        return;
    }
    let Some(client) = desk.workspace.client().cloned() else {
        return;
    };
    let mut writer = desk.write.clone();
    let document = state.frappe_current_document_payload.clone();
    let route = desk.router.current().clone();
    let session = desk.login_generation.current();
    let mut pending = dialog.clone();
    pending.busy = true;
    desk.write.state.confirm_dialog = pending.clone();
    sync_write_dialogs_to_ui(app, desk);
    spawn_erp(
        app.as_weak(),
        move || {
            let result = writer.execute_confirmed_action(&client, document.as_ref());
            (result, writer)
        },
        move |app, (result, writer)| {
            let Some((state, desk)) = active_session(session) else {
                return;
            };
            match &result {
                Ok(ConfirmedActionOutcome::Deleted { .. }) => show_alert("Deleted", "green"),
                Ok(ConfirmedActionOutcome::Cancelled { .. }) => show_alert("Cancelled", "green"),
                Ok(ConfirmedActionOutcome::Amended { .. }) => {}
                Err(err) => show_alert(err.clone(), "red"),
            }
            let mut desk = desk.borrow_mut();
            if desk.write.state.confirm_dialog != pending {
                return;
            }
            desk.write.state.confirm_dialog.close();
            desk.write.state.last_error = writer.state.last_error;
            sync_write_dialogs_to_ui(&app, &desk);
            if desk.router.current() != &route {
                return;
            }
            let mut state = state.borrow_mut();
            match result {
                Ok(ConfirmedActionOutcome::Deleted { .. }) => {
                    navigate_frappe_browser(&app, &mut state, &mut desk);
                }
                Ok(ConfirmedActionOutcome::Cancelled { name, .. }) => {
                    state.frappe_form_dirty = false;
                    state.frappe_current_document_payload = None;
                    refresh_frappe_form(&app, &mut state, &name);
                }
                Ok(ConfirmedActionOutcome::Amended { doc }) => {
                    desk.write.state.mode = writer.state.mode;
                    desk.write.state.dirty = writer.state.dirty;
                    state.frappe_current_document_payload = Some(doc);
                    state.frappe_form_dirty = true;
                    refresh_frappe_form(&app, &mut state, "");
                }
                Err(_) => {}
            }
        },
    );
}

pub(super) fn show_export_outcome(result: Result<ExportOutcome, String>) {
    match result {
        Ok(export) => show_alert(format!("Saved to {}", export.path.display()), "green"),
        Err(err) => show_alert(err, "red"),
    }
}

pub(super) fn start_print(app: &AppWindow, desk: &FullDeskControllers, save_pdf: bool) {
    let Some(client) = desk.workspace.client().cloned() else {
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
