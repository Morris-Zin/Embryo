use super::*;
use crate::frappe_report::export::ExportOutcome;
use crate::runtime::services::alerts::show_alert;

fn active_session(
    generation: u64,
) -> Option<(Rc<RefCell<PilotState>>, Rc<RefCell<FullDeskControllers>>)> {
    let (state, desk) = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone())?;
    let current = desk.borrow().login_generation.is_current(generation);
    current.then_some((state, desk))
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
            if !name.is_empty() {
                crate::frappe_core::route_cache::invalidate_after_write(
                    &app, &mut state.borrow_mut(), &doctype, &name,
                );
            }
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
