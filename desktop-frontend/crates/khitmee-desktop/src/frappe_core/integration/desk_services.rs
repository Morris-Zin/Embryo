use super::*;
use crate::frappe_core::boot::frappe_boot_tz_offset;
use crate::frappe_core::router::RouteTables;
use crate::frappe_workspace::AwesomebarActivation;
use crate::runtime::services::{alerts::show_alert, notifications};
use khitmee_erp::workspace::AwesomebarCatalog;
use reqwest::Url;
use serde_json::{json, Value};
use slint::{Timer, TimerMode};
use std::time::Duration;

const AWESOMEBAR_DEBOUNCE: Duration = Duration::from_millis(300);

pub(super) fn install_boot(app: &AppWindow, desk: &mut FullDeskControllers, boot: Option<&Value>) {
    if let Some(boot) = boot {
        desk.workspace
            .install_awesomebar_catalog(AwesomebarCatalog::from_boot(boot));
        record_recent_route(desk, desk.router.current().clone());
        sync_awesomebar_to_ui(app, desk);
    }
    if let (Some(client), Some(user)) = (
        desk.workspace.client().cloned(),
        desk.workspace.login.logged_user.clone(),
    ) {
        notifications::start(app, client, user, frappe_boot_tz_offset(boot));
    }
}

pub(super) fn record_recent_route(desk: &mut FullDeskControllers, route: Route) {
    let route = match route {
        Route::Home { workspace } if !workspace.is_empty() => json!(["Workspaces", workspace]),
        Route::List { doctype } => json!(["List", doctype]),
        Route::ListReport { doctype } => json!(["List", doctype, "Report"]),
        Route::Form { doctype, name } if !name.is_empty() => json!(["Form", doctype, name]),
        Route::Tree { doctype } => json!(["Tree", doctype]),
        Route::Report { name } => json!(["query-report", name]),
        Route::Dashboard { doctype } => json!(["dashboard-view", doctype]),
        Route::Page { page } => json!([page]),
        _ => return,
    };
    desk.workspace.record_awesomebar_recent_route(&route);
}

pub(super) fn bind(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    bind_awesomebar(app, state, desk);
    let theme = app.global::<Theme>();
    theme.on_navigate_desk_notification({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |doctype, name, link| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if !link.is_empty() && open_desk_link(&app, &mut state, &mut desk, link.as_str()) {
                return;
            }
            let target = if name.is_empty() {
                WorkspaceNavigationTarget::DocTypeList {
                    doctype: doctype.to_string(),
                    view: None,
                }
            } else {
                WorkspaceNavigationTarget::DocumentForm {
                    doctype: doctype.to_string(),
                    name: name.to_string(),
                }
            };
            dispatch_navigation_target(&app, &mut state, &mut desk, target);
        }
    });
    theme.on_open_desk_notification_settings({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let mut desk = desk.borrow_mut();
            if let Some(user) = desk.workspace.login.logged_user.clone() {
                dispatch_navigation_target(
                    &app.unwrap(),
                    &mut state.borrow_mut(),
                    &mut desk,
                    WorkspaceNavigationTarget::DocumentForm {
                        doctype: "Notification Settings".to_owned(),
                        name: user,
                    },
                );
            }
        }
    });
}

fn open_desk_link(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    link: &str,
) -> bool {
    let Some(base) = desk
        .workspace
        .client()
        .and_then(|client| Url::parse(client.base_url()).ok())
    else {
        return false;
    };
    let Ok(url) = base.join(link) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    if url.origin() == base.origin() {
        let mut tables = RouteTables::default();
        for doctype in &state.frappe_doctypes {
            tables.insert_doctype(doctype.clone());
        }
        for workspace in &desk.workspace.workspace.sidebar_items {
            tables.insert_workspace(workspace.name.clone());
        }
        if let Some(boot) = &state.frappe_boot {
            for doctype in boot["user"]["can_read"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                tables.insert_doctype(doctype);
            }
            if let Some(pages) = boot["page_info"].as_object() {
                for page in pages.keys() {
                    tables.insert_page(page);
                }
            }
        }
        let path = url.query().map_or_else(
            || url.path().to_owned(),
            |query| format!("{}?{query}", url.path()),
        );
        if let Ok(route) = Route::parse_with_tables(&path, &tables) {
            navigate_route(app, state, desk, route.clone());
            restore_route_context(app, state, desk, &route);
            return true;
        }
    }
    // Pass the validated URL as one argument to the OS handler.
    #[cfg(target_os = "windows")]
    let opener = "explorer.exe";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let opener = "xdg-open";
    if std::process::Command::new(opener)
        .arg(url.as_str())
        .spawn()
        .is_err()
    {
        show_alert("Could not open link", "red");
    }
    true
}

fn bind_awesomebar(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    let debounce = Rc::new(Timer::default());
    app.on_awesomebar_open_requested({
        let app = app.as_weak();
        let desk = desk.clone();
        let debounce = debounce.clone();
        move || {
            let mut desk = desk.borrow_mut();
            if !desk.workspace.login.authenticated {
                return;
            }
            debounce.stop();
            if desk.workspace.awesomebar.open {
                desk.workspace.close_awesomebar();
            } else {
                desk.workspace.open_awesomebar();
            }
            sync_awesomebar_to_ui(&app.unwrap(), &desk);
        }
    });
    app.on_awesomebar_close_requested({
        let app = app.as_weak();
        let desk = desk.clone();
        let debounce = debounce.clone();
        move || {
            debounce.stop();
            let mut desk = desk.borrow_mut();
            desk.workspace.close_awesomebar();
            sync_awesomebar_to_ui(&app.unwrap(), &desk);
        }
    });
    app.on_awesomebar_query_edited({
        let app = app.as_weak();
        let desk = desk.clone();
        let debounce = debounce.clone();
        move |query| {
            let mut controller = desk.borrow_mut();
            controller.workspace.query_awesomebar(query.as_str());
            sync_awesomebar_to_ui(&app.unwrap(), &controller);
            let app = app.clone();
            let desk = desk.clone();
            debounce.start(TimerMode::SingleShot, AWESOMEBAR_DEBOUNCE, move || {
                let Some(app) = app.upgrade() else { return };
                let mut desk = desk.borrow_mut();
                let request = desk.workspace.begin_awesomebar_hook();
                spawn_search(&app, &desk, request, SearchMode::Hook);
            });
        }
    });
    app.on_awesomebar_move_selection({
        let app = app.as_weak();
        let desk = desk.clone();
        move |delta| {
            let mut desk = desk.borrow_mut();
            desk.workspace.move_awesomebar_selection(delta);
            sync_awesomebar_to_ui(&app.unwrap(), &desk);
        }
    });
    let activate = {
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        let debounce = debounce.clone();
        move |index| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            match desk.workspace.awesomebar.activate_action(index) {
                Some(AwesomebarActivation::Navigate(target)) => {
                    debounce.stop();
                    sync_awesomebar_to_ui(&app, &desk);
                    let mut state = state.borrow_mut();
                    if let WorkspaceNavigationTarget::ExternalUrl { url } = &target {
                        open_desk_link(&app, &mut state, &mut desk, url);
                    } else {
                        dispatch_navigation_target(&app, &mut state, &mut desk, target);
                    }
                }
                Some(AwesomebarActivation::GlobalSearch(query)) => {
                    debounce.stop();
                    start_global_search(&app, &mut desk, &query);
                }
                None => {}
            }
        }
    };
    let activate_selected = activate.clone();
    app.on_awesomebar_activate_selected(move || activate_selected(None));
    app.on_awesomebar_item_activated(move |index| {
        if let Ok(index) = usize::try_from(index) {
            activate(Some(index));
        }
    });
    app.on_awesomebar_global_search_requested({
        let app = app.as_weak();
        let desk = desk.clone();
        move |query| {
            debounce.stop();
            start_global_search(&app.unwrap(), &mut desk.borrow_mut(), query.as_str());
        }
    });
}

enum SearchMode {
    Hook,
    Global,
}

fn start_global_search(app: &AppWindow, desk: &mut FullDeskControllers, query: &str) {
    let request = desk.workspace.begin_global_search(query);
    spawn_search(app, desk, request, SearchMode::Global);
}

fn spawn_search(
    app: &AppWindow,
    desk: &FullDeskControllers,
    request: Option<(ErpClient, u64, String)>,
    mode: SearchMode,
) {
    sync_awesomebar_to_ui(app, desk);
    let Some((client, revision, query)) = request else {
        return;
    };
    spawn_erp(
        app.as_weak(),
        move || {
            match mode {
                SearchMode::Hook => client.awesomebar_hook_results(&query),
                SearchMode::Global => client.global_search(&query, 0, 20),
            }
            .map_err(|err| workspace_async_error(err.as_ref()))
        },
        move |app, result| {
            let Some((state, desk)) = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone())
            else {
                return;
            };
            if result.as_ref().is_err_and(|err| err.session_expired)
                && desk
                    .borrow()
                    .workspace
                    .is_current_awesomebar_request(revision)
            {
                force_session_expired(&app, &state, &desk);
                return;
            }
            let mut desk = desk.borrow_mut();
            if desk.workspace.is_current_awesomebar_request(revision) {
                if let Err(err) = &result {
                    show_alert(err.message.clone(), "red");
                }
                desk.workspace
                    .finish_awesomebar_results(revision, result.unwrap_or_default());
                sync_awesomebar_to_ui(&app, &desk);
            }
        },
    );
}
