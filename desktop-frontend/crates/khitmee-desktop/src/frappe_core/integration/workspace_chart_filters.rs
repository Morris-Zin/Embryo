use super::{active_client, dialog_field_to_slint, slint_model, spawn_desk_load, sync_workspace_to_ui,
    AppWindow, FullDeskControllers, PilotState};
use crate::frappe_workspace::chart_filters::ChartFilterDialog;
use crate::runtime::RouteGeneration;
use serde_json::Value;
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

pub(super) fn bind(app: &AppWindow, state: &Rc<RefCell<PilotState>>, desk: &Rc<RefCell<FullDeskControllers>>) {
    let generation = RouteGeneration::default();
    app.on_workspace_chart_filters({
        let (app, state, desk, generation) = (app.as_weak(), state.clone(), desk.clone(), generation.clone());
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let desk = desk.borrow();
            let Some(client) = active_client(&mut state, &desk) else { return; };
            let Some(page) = desk.workspace.workspace.current_page.as_ref() else { return; };
            let Some(chart) = page.charts.iter().find(|chart| chart.chart_name == name.as_str()) else { return; };
            let (name, filters) = (name.to_string(), chart.effective_filters.clone());
            let bind_route = desk.router.current().clone();
            let user = desk.workspace.login.logged_user.clone().unwrap_or_else(|| client.username().to_owned());
            let boot = state.frappe_boot.clone().unwrap_or(Value::Null);
            spawn_desk_load(&app, &generation, move || ChartFilterDialog::load(&client, name, user, &boot, &filters),
                move |app, _, desk, result| {
                    if desk.router.current() != &bind_route { return; }
                    match result {
                        Ok(dialog) => {
                            app.set_workspace_chart_filter_title(format!("Set Filters for {}", dialog.name()).into());
                            app.set_workspace_chart_filter_error(if dialog.fields.is_empty() { "No Filters Set".into() } else { "".into() });
                            app.set_workspace_chart_filter_fields(slint_model(dialog.fields.iter().map(|field| {
                                let mut control = dialog_field_to_slint(field);
                                if control.fieldtype == "Link" { control.fieldtype = "Data".into(); }
                                control
                            }).collect()));
                            desk.workspace_chart_dialog = Some(dialog);
                        }
                        Err(error) => show_error(app, error.to_string()),
                    }
                });
        }
    });
    app.on_workspace_chart_filter_edit({
        let desk = desk.clone();
        move |key, value| {
            if let Some(dialog) = desk.borrow_mut().workspace_chart_dialog.as_mut() { dialog.edit(&key, &value); }
        }
    });
    app.on_workspace_chart_filter_close({
        let (app, desk, generation) = (app.as_weak(), desk.clone(), generation.clone());
        move || {
            generation.bump();
            desk.borrow_mut().workspace_chart_dialog = None;
            app.unwrap().set_workspace_chart_filter_title("".into());
        }
    });
    app.on_workspace_chart_filter_save({
        let (app, state, desk) = (app.as_weak(), state.clone(), desk.clone());
        move || {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let Some(client) = active_client(&mut state.borrow_mut(), &desk) else { return; };
            let Some(dialog) = desk.workspace_chart_dialog.as_ref() else { return; };
            if let Some(label) = dialog.missing_field() {
                app.set_workspace_chart_filter_error(format!("Please set {label}").into());
                return;
            }
            let Some(chart) = desk.workspace.workspace.current_page.as_ref()
                .and_then(|page| page.charts.iter().find(|chart| chart.chart_name == dialog.name())).cloned() else { return; };
            let dialog = desk.workspace_chart_dialog.take().unwrap();
            let route = desk.router.current().clone();
            app.set_workspace_chart_filter_title("".into());
            crate::runtime::spawn_erp(app.as_weak(), move || dialog.save(&client, chart), move |app, result| {
                super::with_desk_state(|_, desk| {
                    if desk.router.current() != &route { return; }
                    match result {
                        Ok((chart, error)) => {
                            if let Some(current) = desk.workspace.workspace.current_page.as_mut()
                                .and_then(|page| page.charts.iter_mut().find(|current| current.chart_name == chart.chart_name)) {
                                *current = chart;
                                sync_workspace_to_ui(&app, desk);
                            }
                            if let Some(error) = error { show_error(&app, error); }
                        }
                        Err(error) => show_error(&app, error.to_string()),
                    }
                });
            });
        }
    });
}

fn show_error(app: &AppWindow, error: String) {
    app.set_frappe_message_title("Error".into());
    app.set_frappe_message_text(error.into());
    app.set_frappe_message_open(true);
}
