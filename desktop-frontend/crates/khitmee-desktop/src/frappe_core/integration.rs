// Khitmee Desktop native Frappe rendering engine.
#![allow(dead_code)]

mod desk_services;
mod desk_writes;

use crate::frappe_core::{
    active_frappe_doctype, live_erp_client, refresh_frappe_form, refresh_frappe_tree,
    show_form_pick_document_empty_state, slint_model, PilotState,
};
use crate::frappe_report::export::ExportFormat;
use crate::frappe_report::ReportController;
use crate::frappe_views::{CalendarMode, FrappeViewMode, FrappeViewsController};
use crate::frappe_workspace::{WorkspaceController, WorkspaceNavigationTarget};
use crate::runtime::services::alerts::show_alert;
use crate::runtime::{spawn_erp, RouteGeneration};
use super::router::{ListViewState, RouteViewState};
use crate::frappe_write::{
    CommentAssignState, ConfirmActionKind, ConfirmedActionOutcome, DialogFieldSpec,
    FrappeWriteController,
};
use crate::*;
use chrono::Local;
use khitmee_erp::report::ReportBuilderRequest;
use khitmee_erp::workspace::{parse_workspace_sidebar_items, SessionInfo, WorkspacePage, WorkspaceSidebarItem};
use khitmee_erp::{friendly_message, is_session_expired_error, ErpClient};
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::env;
use std::rc::Rc;

thread_local! {
    static WORKSPACE_ASYNC_CONTEXT: RefCell<
        Option<(Rc<RefCell<PilotState>>, Rc<RefCell<FullDeskControllers>>)>,
    > = RefCell::new(None);
}

#[derive(Debug)]
struct WorkspaceAsyncError {
    message: String,
    session_expired: bool,
}

fn workspace_async_error(err: &(dyn std::error::Error + 'static)) -> WorkspaceAsyncError {
    WorkspaceAsyncError {
        message: friendly_message(err),
        session_expired: is_session_expired_error(err),
    }
}

fn session_expired_error() -> WorkspaceAsyncError {
    WorkspaceAsyncError {
        message: "Session expired, please sign in again".to_owned(),
        session_expired: true,
    }
}

fn ensure_authenticated_session(client: &ErpClient) -> Result<(), WorkspaceAsyncError> {
    match client.get_logged_user() {
        Ok(user) if user.eq_ignore_ascii_case("Guest") => Err(session_expired_error()),
        Ok(_) => Ok(()),
        Err(err) if is_session_expired_error(err.as_ref()) => Err(session_expired_error()),
        Err(_) => Ok(()),
    }
}

enum WorkspaceAsyncMessage {
    Login {
        generation: u64,
        username: String,
        remember_server: bool,
        result: Result<AuthenticatedSession, String>,
    },
    Sidebar {
        generation: u64,
        result: Result<(Vec<WorkspaceSidebarItem>, Option<serde_json::Value>), WorkspaceAsyncError>,
    },
    WorkspacePage {
        generation: u64,
        result: Result<WorkspacePage, WorkspaceAsyncError>,
    },
}

pub(crate) struct AuthenticatedSession {
    client: ErpClient,
    session: SessionInfo,
    boot: Option<serde_json::Value>,
}

impl AuthenticatedSession {
    pub(crate) fn load(client: ErpClient, session: SessionInfo) -> Self {
        let boot = client.app_html().ok()
            .and_then(|html| crate::frappe_core::boot::frappe_extract_boot(&html));
        client.system_defaults();
        Self { client, session, boot }
    }
}

pub(crate) const DEFAULT_FRAPPE_DOCTYPE: &str = "Sales Invoice";
pub(crate) const DEFAULT_TREE_DOCTYPE: &str = "Account";
pub(crate) const DEFAULT_KANBAN_DOCTYPE: &str = "Task";

pub(crate) fn configured_doctype_override() -> Option<String> {
    env::var("KHITMEE_FRAPPE_DOCTYPE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn configured_document_override() -> Option<String> {
    env::var("KHITMEE_FRAPPE_DOCUMENT")
        .ok()
        .or_else(|| env::var("KHITMEE_FRAPPE_DOC").ok())
        .or_else(|| env::var("KHITMEE_DOCUMENT_NAME").ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(crate) fn default_doctype_for_screen(screen: i32) -> &'static str {
    match screen {
        7 => DEFAULT_TREE_DOCTYPE,
        12 => DEFAULT_KANBAN_DOCTYPE,
        _ => DEFAULT_FRAPPE_DOCTYPE,
    }
}

pub(crate) fn choose_context_doctype(
    screen: i32,
    current: &str,
    configured_override: Option<&str>,
) -> String {
    if let Some(value) = configured_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return value.to_owned();
    }
    if !current.trim().is_empty() {
        return current.trim().to_owned();
    }
    default_doctype_for_screen(screen).to_owned()
}

fn normalized_report_key(key: &str) -> String {
    key.trim_matches('`')
        .rsplit('.')
        .next()
        .unwrap_or(key)
        .trim_matches('`')
        .to_owned()
}

fn latest_document_matching(
    client: &ErpClient,
    doctype: &str,
    filters: serde_json::Value,
) -> Option<String> {
    let fieldnames = vec!["modified".to_owned()];
    let payload = client
        .document_list_raw(doctype, &fieldnames, filters, 0, 1, "modified desc")
        .ok()?;
    let keys = payload.get("keys")?.as_array()?;
    let name_pos = keys.iter().position(|key| {
        key.as_str()
            .map(|key| normalized_report_key(key) == "name")
            .unwrap_or(false)
    })?;
    payload
        .get("values")?
        .as_array()?
        .first()?
        .as_array()?
        .get(name_pos)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(crate) fn latest_submitted_document(client: &ErpClient, doctype: &str) -> Option<String> {
    latest_document_matching(
        client,
        doctype,
        serde_json::json!([[doctype, "docstatus", "=", 1]]),
    )
}

pub(crate) fn latest_document(client: &ErpClient, doctype: &str) -> Option<String> {
    latest_submitted_document(client, doctype)
        .or_else(|| latest_document_matching(client, doctype, serde_json::json!([])))
}

pub(crate) fn form_document_fallback(client: &ErpClient, doctype: &str) -> Option<String> {
    configured_document_override().or_else(|| latest_document(client, doctype))
}

pub(crate) fn route_doctype(route: &Route) -> Option<&str> {
    match route {
        Route::List { doctype }
        | Route::Form { doctype, .. }
        | Route::NewForm { doctype }
        | Route::Tree { doctype }
        | Route::Dashboard { doctype }
        | Route::Kanban { doctype, .. }
        | Route::Calendar { doctype }
        | Route::ListReport { doctype }
        | Route::Print { doctype, .. } => Some(doctype.as_str()),
        Route::Home { .. } | Route::Report { .. } | Route::Page { .. } | Route::Counter(_) | Route::Login => None,
    }
}

fn contextual_route_doctype(screen: i32, doctype: &str, state: &PilotState) -> String {
    if !doctype.trim().is_empty() {
        return doctype.trim().to_owned();
    }
    choose_context_doctype(screen, active_frappe_doctype(state), configured_doctype_override().as_deref())
}

fn configured_report_name() -> String {
    named_report_override().unwrap_or_else(|| "General Ledger".to_owned())
}

fn named_report_override() -> Option<String> {
    env::var("KHITMEE_REPORT_NAME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn startup_report_route(
    screen_name: Option<&str>,
    doctype: Option<String>,
    report: Option<String>,
) -> Route {
    if screen_name == Some("frappe-report") && report.is_none() {
        if let Some(doctype) = doctype {
            return Route::ListReport { doctype };
        }
    }
    Route::Report {
        name: report.unwrap_or_else(|| "General Ledger".to_owned()),
    }
}

fn report_route_name_with_default(current_name: &str, default_name: &str) -> String {
    let trimmed = current_name.trim();
    if trimmed.is_empty() || trimmed == "Report" {
        default_name.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn report_route_name(current_name: &str) -> String {
    report_route_name_with_default(current_name, &configured_report_name())
}

fn should_open_report_route(current_name: &str, has_result: bool, route_name: &str) -> bool {
    !route_name.trim().is_empty() && (current_name != route_name || !has_result)
}

pub(crate) fn route_for_screen(
    screen: i32,
    state: &PilotState,
    desk: &FullDeskControllers,
) -> Route {
    let active_doctype = || {
        choose_context_doctype(
            screen,
            active_frappe_doctype(state),
            configured_doctype_override().as_deref(),
        )
    };
    match screen {
        0..=4 => Route::Counter(screen),
        5 => Route::List {
            doctype: active_doctype(),
        },
        6 => Route::Form {
            doctype: active_doctype(),
            name: state.frappe_current_document.clone(),
        },
        7 => Route::Tree {
            doctype: active_doctype(),
        },
        8 => Route::Login,
        9 => Route::Home {
            workspace: desk.workspace.workspace.active_workspace.clone(),
        },
        10 => Route::Report {
            name: report_route_name(&desk.report.state().report_name),
        },
        11 => Route::Dashboard {
            doctype: active_doctype(),
        },
        12 => Route::Kanban {
            doctype: active_doctype(),
            board: desk.views.kanban.active_board_name.clone(),
        },
        13 => Route::Calendar {
            doctype: active_doctype(),
        },
        14 => Route::Print {
            doctype: active_doctype(),
            name: if desk.active_document.is_empty() {
                state.frappe_current_document.clone()
            } else {
                desk.active_document.clone()
            },
            format: desk.views.print_preview.active_print_format.clone(),
        },
        _ => Route::Home {
            workspace: desk.workspace.workspace.active_workspace.clone(),
        },
    }
}

fn normalize_route(route: Route, state: &PilotState, desk: &FullDeskControllers) -> Route {
    match route.canonicalize() {
        Route::Home { workspace } => Route::Home {
            workspace: workspace.trim().to_owned(),
        },
        Route::List { doctype } => Route::List {
            doctype: contextual_route_doctype(5, &doctype, state),
        },
        Route::ListReport { doctype } => Route::ListReport {
            doctype: contextual_route_doctype(5, &doctype, state),
        },
        Route::Form { doctype, name } => Route::Form {
            doctype: contextual_route_doctype(6, &doctype, state),
            name,
        },
        Route::NewForm { doctype } => Route::NewForm {
            doctype: contextual_route_doctype(6, &doctype, state),
        },
        Route::Tree { doctype } => Route::Tree {
            doctype: contextual_route_doctype(7, &doctype, state),
        },
        Route::Dashboard { doctype } => Route::Dashboard {
            doctype: contextual_route_doctype(11, &doctype, state),
        },
        Route::Kanban { doctype, board } => Route::Kanban {
            doctype: contextual_route_doctype(12, &doctype, state),
            board,
        },
        Route::Calendar { doctype } => Route::Calendar {
            doctype: contextual_route_doctype(13, &doctype, state),
        },
        Route::Print {
            doctype,
            name,
            format,
        } => Route::Print {
            doctype: contextual_route_doctype(14, &doctype, state),
            name: if name.trim().is_empty() {
                state.frappe_current_document.clone()
            } else {
                name
            },
            format: if format.trim().is_empty() {
                desk.views.print_preview.active_print_format.clone()
            } else {
                format
            },
        },
        other => other,
    }
}

pub(crate) fn apply_router_route(
    app: &AppWindow,
    route: &Route,
    can_go_back: bool,
    can_go_forward: bool,
) {
    app.set_current_screen(route.screen_id());
    app.set_shell_page_title(route.page_title().into());
    app.set_shell_window_title(route.window_title().into());
    app.set_shell_breadcrumb(match route {
        Route::Home { workspace } => workspace.clone(),
        Route::Counter(_) => route.page_title(),
        _ => route.breadcrumb(),
    }.into());
    let doctype_crumb = match route {
        Route::Form { doctype, name } if !name.is_empty() => doctype.as_str(),
        Route::NewForm { doctype } | Route::Print { doctype, .. } => doctype.as_str(),
        _ => "",
    };
    app.set_shell_doctype_crumb(doctype_crumb.into());
    app.set_shell_form_crumb(matches!(route, Route::Form { name, .. } if !name.is_empty()));
    app.set_shell_can_go_back(can_go_back);
    app.set_shell_can_go_forward(can_go_forward);
    if Route::is_frappe_screen(route.screen_id()) && route.screen_id() != 8 {
        app.invoke_focus_desk_shortcuts();
    }
}

fn apply_route_context(state: &mut PilotState, desk: &mut FullDeskControllers, route: &Route) {
    if let Some(doctype) = route_doctype(route).map(str::to_owned) {
        select_or_push_doctype(state, &doctype);
        let boot = state.frappe_boot.as_ref();
        let module = state
            .frappe_metadata
            .get(&doctype)
            .and_then(|metadata| crate::frappe_core::boot::frappe_root_meta(metadata, &doctype))
            .and_then(|metadata| metadata.get("module")?.as_str().map(str::to_owned))
            .unwrap_or_default();
        let shell = crate::frappe_core::boot::frappe_shell_for_doctype(boot, &doctype, &module);
        state.frappe_active_workspace =
            crate::frappe_core::boot::frappe_workspace_for_doctype(boot, &shell, &doctype);
        desk.active_doctype = doctype.clone();
        desk.views.active_doctype = doctype;
    }
    match route {
        Route::Form { name, .. } => {
            desk.active_document = name.clone();
            if !name.is_empty() {
                state.frappe_current_document = name.clone();
            }
        }
        Route::Print { name, format, .. } => {
            desk.active_document = name.clone();
            if !format.is_empty() {
                desk.views.print_preview.active_print_format = format.clone();
            }
        }
        Route::Kanban { board, .. } if !board.is_empty() => {
            desk.views.kanban.active_board_name = board.clone();
        }
        _ => {}
    }
}

pub(crate) fn navigate_route(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    route: Route,
) {
    let route = normalize_route(route, state, desk);
    let changed = desk.router.current() != &route;
    if changed {
        app.set_shell_busy(false);
        desk.view_generation.bump();
        snapshot_active_view(app, state, desk);
        clear_list_route_filters(state, desk);
        app.set_frappe_list_scroll_y(0.0);
        if matches!(route, Route::List { .. }) {
            state.frappe_list_preferences_doctype.clear();
        }
    }
    apply_route_context(state, desk, &route);
    let (current, can_go_back, can_go_forward) = {
        let current = desk.router.navigate(route).clone();
        (
            current,
            desk.router.can_go_back(),
            desk.router.can_go_forward(),
        )
    };
    desk_services::record_recent_route(desk, current.clone());
    apply_router_route(app, &current, can_go_back, can_go_forward);
    if changed {
        enter_counter_route(app, state, desk, &current);
    }
    app.set_frappe_active_workspace(state.frappe_active_workspace.clone().into());
    sync_route_sidebar(app, desk);
}

fn enter_counter_route(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &FullDeskControllers,
    route: &Route,
) {
    if let Route::Counter(screen) = route {
        app.set_shell_busy(false);
        load_counter_route(app, state, desk, *screen, false);
    }
}

pub(crate) fn navigate_frappe_browser(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let is_tree = active_client(state, desk)
        .and_then(|client| frappe_metadata_for(state, &client, &doctype))
        .and_then(|metadata| {
            frappe_root_meta(&metadata, &doctype)
                .map(|meta| frappe_core::tree::frappe_meta_is_tree_view(&metadata, &meta))
        })
        .unwrap_or(false);
    let route = if is_tree { Route::Tree { doctype } } else { Route::List { doctype } };
    if desk.router.current() != &route {
        navigate_route(app, state, desk, route);
        state.frappe_filter.clear();
        state.frappe_filters.clear();
        state.frappe_limit = state.frappe_page_size;
    }
    refresh_frappe_list(app, state);
    sync_route_sidebar(app, desk);
}

fn restore_route_context(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    route: &Route,
) {
    apply_route_context(state, desk, route);
    match route {
        Route::Home { workspace } => {
            let workspace = if workspace.is_empty() {
                landing_workspace(state.frappe_boot.as_ref(), &desk.workspace.workspace.sidebar_items)
            } else {
                workspace.clone()
            };
            if !workspace.is_empty() {
                let _ = desk.workspace.select_workspace(&workspace);
                sync_workspace_to_ui(app, desk);
            }
        }
        Route::List { .. } | Route::Tree { .. } => {
            refresh_frappe_list(app, state);
        }
        Route::ListReport { doctype } => {
            load_report_builder(app, state, desk, doctype);
        }
        Route::Form { doctype, name } => {
            let resolved_name = if !name.trim().is_empty() {
                Some(name.clone())
            } else {
                active_client(state, desk)
                    .and_then(|client| form_document_fallback(&client, doctype))
            };
            if let Some(document_name) = resolved_name {
                state.frappe_current_document = document_name.clone();
                desk.active_document = document_name.clone();
                refresh_frappe_form(app, state, &document_name);
            } else {
                desk.active_document.clear();
                show_form_pick_document_empty_state(app, state, doctype);
            }
        }
        Route::NewForm { doctype } => {
            desk.active_document.clear();
            state.frappe_current_document = String::new();
            state.frappe_current_document_payload = Some(serde_json::json!({
                "doctype": doctype,
                "docstatus": 0,
            }));
            state.frappe_form_dirty = true;
            refresh_frappe_form(app, state, "");
        }
        Route::Report { name } => {
            if should_open_report_route(
                &desk.report.state().report_name,
                desk.report.state().result.is_some(),
                name,
            ) {
                if let Some(client) = active_client(state, desk) {
                    let _ = desk.report.open_query_report(&client, name);
                    sync_report_to_ui(app, desk);
                }
            }
        }
        Route::Dashboard { .. } | Route::Kanban { .. } | Route::Calendar { .. } | Route::Print { .. } => {
            load_view_route(app, state, desk, route);
        }
        Route::Counter(_) | Route::Page { .. } | Route::Login => {}
    }
}

fn load_report_builder(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: &str,
) {
    desk.views.active_view = FrappeViewMode::Report;
    app.set_frappe_active_view(FrappeViewMode::Report.as_str().into());
    let Some(client) = active_client(state, desk) else { return };
    let mut request = ReportBuilderRequest::new(doctype, vec!["name".into()]);
    request.page_length = 20;
    request.order_by = Some("creation desc".into());
    let doctype = doctype.to_owned();
    desk.report.configure_report_builder(request);
    let mut report = desk.report.clone();
    desk.report.state_mut().is_loading = true;
    sync_report_to_ui(app, desk);

    let generation = desk.view_generation.clone();
    let token = generation.bump();
    spawn_erp(app.as_weak(), move || {
        if let Some(meta) = client.doctype_metadata(&doctype).ok()
            .and_then(|metadata| frappe_root_meta(&metadata, &doctype))
        {
            report.set_builder_columns(report_builder_fields(&meta), meta);
        }
        let _ = report.run_active_report(&client, false);
        report
    }, move |app, report| {
        if !generation.is_current(token) {
            return;
        }
        WORKSPACE_ASYNC_CONTEXT.with(|context| {
            let Some((_, desk)) = context.borrow().clone() else { return };
            let mut desk = desk.borrow_mut();
            desk.report = report;
            sync_report_to_ui(&app, &desk);
        });
    });
}

fn report_builder_fields(meta: &serde_json::Value) -> Vec<String> {
    let mut fields = vec!["name".to_owned(), "docstatus".to_owned()];
    let mut add = |field: &str| {
        if !field.is_empty() && !fields.iter().any(|existing| existing == field) {
            fields.push(field.to_owned());
        }
    };
    for field in ["title_field", "image_field"] {
        if let Some(name) = meta[field].as_str() {
            add(name);
        }
    }
    for field in meta["fields"].as_array().into_iter().flatten() {
        if (frappe_boolish(field.get("in_list_view")) || frappe_boolish(field.get("in_standard_filter")))
            && !frappe_boolish(field.get("report_hide"))
            && !frappe_boolish(field.get("is_virtual"))
            && !matches!(field["fieldtype"].as_str(), Some(
                "Section Break" | "Column Break" | "Tab Break" | "Table" | "Table MultiSelect"
                | "HTML" | "Button" | "Image" | "Fold" | "Heading"
            ))
        {
            if let Some(name) = field["fieldname"].as_str() {
                add(name);
            }
        }
    }
    fields
}

fn queue_view_work(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    job: impl FnOnce(&mut FrappeViewsController, &ErpClient) + Send + 'static,
) {
    let Some(client) = active_client(state, desk) else {
        sync_views_to_ui(app, desk);
        return;
    };
    let generation = desk.view_generation.clone();
    let token = generation.bump();
    let mut views = desk.views.clone();
    set_active_view_loading(&mut desk.views, true);
    sync_views_to_ui(app, desk);
    spawn_erp(app.as_weak(), move || {
        job(&mut views, &client);
        set_active_view_loading(&mut views, false);
        views
    }, move |app, views| {
        if !generation.is_current(token) {
            return;
        }
        WORKSPACE_ASYNC_CONTEXT.with(|context| {
            let Some((_, desk)) = context.borrow().clone() else { return };
            let mut desk = desk.borrow_mut();
            let resolved_route = match desk.router.current() {
                Route::Kanban { doctype, board } if board != &views.kanban.active_board_name
                    && !views.kanban.active_board_name.is_empty() => Some(Route::Kanban {
                        doctype: doctype.clone(),
                        board: views.kanban.active_board_name.clone(),
                    }),
                Route::Print { doctype, name, format } if !views.print_preview.document_name.is_empty()
                    && (name != &views.print_preview.document_name || format != &views.print_preview.active_print_format) => Some(Route::Print {
                        doctype: doctype.clone(),
                        name: views.print_preview.document_name.clone(),
                        format: views.print_preview.active_print_format.clone(),
                    }),
                _ => None,
            };
            if let Some(route) = resolved_route {
                desk.router.replace_current(route);
                apply_router_route(&app, desk.router.current(), desk.router.can_go_back(), desk.router.can_go_forward());
            }
            desk.views = views;
            sync_views_to_ui(&app, &desk);
        });
    });
}

fn set_active_view_loading(views: &mut FrappeViewsController, loading: bool) {
    match views.active_view {
        FrappeViewMode::Dashboard => views.dashboard.loading = loading,
        FrappeViewMode::Kanban => views.kanban.loading = loading,
        FrappeViewMode::Calendar => views.calendar.loading = loading,
        FrappeViewMode::PrintPreview => views.print_preview.loading = loading,
        _ => {}
    }
}

fn load_view_route(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, route: &Route) {
    let (doctype, mode) = match route {
        Route::Dashboard { doctype } => (doctype, FrappeViewMode::Dashboard),
        Route::Kanban { doctype, board } => {
            desk.views.kanban.active_board_name = board.clone();
            (doctype, FrappeViewMode::Kanban)
        }
        Route::Calendar { doctype } => (doctype, FrappeViewMode::Calendar),
        Route::Print { doctype, format, .. } => {
            desk.views.print_preview.active_print_format = format.clone();
            (doctype, FrappeViewMode::PrintPreview)
        }
        _ => return,
    };
    desk.views.active_doctype = doctype.clone();
    desk.views.active_view = mode;
    let route = route.clone();
    let doctype = doctype.clone();
    queue_view_work(app, state, desk, move |views, client| {
        if let Route::Print { name, .. } = route {
            let _ = views.open_print_preview(&doctype, &name, Some(client));
        } else {
            let _ = views.switch_view(mode, &doctype, Some(client));
        }
    });
}

fn navigate_view_route(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, route: Route) {
    navigate_route(app, state, desk, route);
    let route = desk.router.current().clone();
    load_view_route(app, state, desk, &route);
}

fn open_new_view_form(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    fields: impl IntoIterator<Item = (String, serde_json::Value)>,
) {
    let doctype = desk.views.active_doctype.clone();
    navigate_route(app, state, desk, Route::NewForm { doctype: doctype.clone() });
    let mut draft = serde_json::Map::from_iter(fields);
    draft.insert("doctype".into(), doctype.into());
    draft.insert("docstatus".into(), 0.into());
    state.frappe_current_document.clear();
    state.frappe_current_document_payload = Some(serde_json::Value::Object(draft));
    state.frappe_form_dirty = true;
    state.frappe_active_tab = 0;
    refresh_frappe_form(app, state, "");
}

fn snapshot_active_view(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers) {
    let snapshot = match desk.router.current() {
        Route::List { .. } => RouteViewState::List(ListViewState {
            search: state.frappe_filter.clone(),
            filters: state.frappe_filters.clone(),
            route_filters: desk
                .list_route_filters
                .clone(),
            saved_filters: state.frappe_list_saved_filters.clone(),
            sort_field: state.frappe_sort_field.clone(),
            sort_ascending: state.frappe_sort_ascending,
            page_size: state.frappe_page_size,
            limit: state.frappe_limit,
            scroll_y: app.get_frappe_list_scroll_y().round() as i32,
        }),
        Route::Form { .. } | Route::NewForm { .. } => {
            RouteViewState::Form { tab: state.frappe_active_tab }
        }
        Route::Counter(2) => RouteViewState::InvoiceList {
            filter: state.invoice_filter.clone(),
            limit: state.invoice_limit,
            ascending: state.invoice_sort_ascending,
        },
        Route::Counter(3) => RouteViewState::InvoiceDetail {
            name: state.invoice_detail_name.clone(),
        },
        _ => RouteViewState::None,
    };
    desk.router.snapshot_current(snapshot);
}

pub(crate) fn navigate_router_history(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    forward: bool,
) -> bool {
    snapshot_active_view(app, state, desk);
    let route = if forward {
        desk.router.forward().cloned()
    } else {
        desk.router.back().cloned()
    };
    let Some(route) = route else {
        return false;
    };
    app.set_shell_busy(false);
    desk.view_generation.bump();
    clear_list_route_filters(state, desk);
    let mut scroll_y = 0;
    match (&route, desk.router.current_view().clone()) {
        (Route::List { doctype }, RouteViewState::List(view)) => {
            state.frappe_filter = view.search;
            state.frappe_filters = view.filters;
            state.frappe_list_preferences_doctype = doctype.clone();
            state.frappe_list_saved_filters = view.saved_filters;
            state.frappe_sort_field = view.sort_field;
            state.frappe_sort_ascending = view.sort_ascending;
            state.frappe_page_size = view.page_size;
            state.frappe_limit = view.limit;
            scroll_y = view.scroll_y;
            if let Some(filters) = view.route_filters {
                apply_list_route_filters(state, desk, filters);
            }
        }
        (Route::Form { .. } | Route::NewForm { .. }, snapshot) => {
            state.frappe_form_dirty = false;
            state.frappe_current_document_payload = None;
            state.frappe_active_tab = match snapshot {
                RouteViewState::Form { tab } => tab,
                _ => 0,
            };
        }
        (Route::Counter(2), RouteViewState::InvoiceList { filter, limit, ascending }) => {
            app.set_invoice_filter_text(filter.clone().into());
            app.set_invoice_sort_label(if ascending { "Oldest" } else { "Newest" }.into());
            state.invoice_filter = filter;
            state.invoice_limit = limit;
            state.invoice_sort_ascending = ascending;
        }
        (Route::Counter(3), RouteViewState::InvoiceDetail { name }) => {
            state.invoice_detail_name = name;
        }
        _ => {}
    }
    apply_router_route(
        app,
        &route,
        desk.router.can_go_back(),
        desk.router.can_go_forward(),
    );
    restore_route_context(app, state, desk, &route);
    enter_counter_route(app, state, desk, &route);
    app.set_frappe_list_scroll_y(scroll_y as f32);
    desk_services::record_recent_route(desk, route);
    app.set_frappe_active_workspace(state.frappe_active_workspace.clone().into());
    sync_route_sidebar(app, desk);
    true
}

pub struct FullDeskControllers {
    pub workspace: WorkspaceController,
    pub report: ReportController,
    pub write: FrappeWriteController,
    pub views: FrappeViewsController,
    pub active_doctype: String,
    pub active_document: String,
    login_generation: RouteGeneration,
    workspace_generation: RouteGeneration,
    view_generation: RouteGeneration,
    pub router: Router,
    list_route_filters: Option<Vec<serde_json::Value>>,
    /// Route requested at startup (KHITMEE_INITIAL_SCREEN) while auto-login is in flight;
    /// restored (with its data load) once the async login succeeds.
    pending_initial_route: Option<Route>,
    pub(crate) pending_desk_path: Option<String>,
    pub(crate) saved_route_tables: super::router::RouteTables,
    pub(crate) sidebar_pending: bool,
    sidebar_generation: RouteGeneration,
}

impl FullDeskControllers {
    pub fn new(default_server_url: &str) -> Self {
        let today = Local::now().date_naive();
        Self {
            workspace: WorkspaceController::new(default_server_url),
            report: ReportController::new("MMK"),
            write: FrappeWriteController::new(),
            views: FrappeViewsController::new("Sales Invoice", today),
            active_doctype: "Sales Invoice".to_owned(),
            active_document: String::new(),
            login_generation: RouteGeneration::default(),
            workspace_generation: RouteGeneration::default(),
            view_generation: RouteGeneration::default(),
            router: Router::default(),
            list_route_filters: None,
            pending_initial_route: None,
            pending_desk_path: None,
            saved_route_tables: super::router::RouteTables::new(),
            sidebar_pending: false,
            sidebar_generation: RouteGeneration::default(),
        }
    }
}

fn active_client(state: &mut PilotState, desk: &FullDeskControllers) -> Option<ErpClient> {
    if let Some(client) = desk.workspace.client() {
        state.sysdefaults = client.system_defaults();
        crate::format::set_site_sysdefaults(state.sysdefaults.clone());
        state.erp_client = Some(client.clone());
        return Some(client.clone());
    }
    live_erp_client(state)
}

fn landing_workspace(boot: Option<&serde_json::Value>, sidebar: &[WorkspaceSidebarItem]) -> String {
    let user = boot.and_then(|boot| boot.get("user"));
    let preferred = user
        .and_then(|user| user.get("default_workspace"))
        .or_else(|| boot.and_then(|boot| boot.get("default_workspace")));
    let last = user
        .and_then(|user| user.get("last_workspace"))
        .or_else(|| boot.and_then(|boot| boot.get("last_workspace")));
    let workspace_name = |value: Option<&serde_json::Value>| {
        value
            .and_then(|value| value.as_str().or_else(|| value.get("name")?.as_str()))
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned)
    };
    workspace_name(preferred)
        .or_else(|| workspace_name(last))
        .or_else(|| {
            sidebar
                .iter()
                .find(|item| item.name.eq_ignore_ascii_case("Home"))
                .or_else(|| sidebar.first())
                .map(|item| item.name.clone())
        })
        .unwrap_or_default()
}


fn start_login_async(
    app: &AppWindow,
    desk: &Rc<RefCell<FullDeskControllers>>,
    persist_session: bool,
) -> Result<(), String> {
    let (server_url, username, password, remember_server, generation) = {
        let mut desk_ref = desk.borrow_mut();
        let (server_url, username, password) = desk_ref.workspace.begin_login()?;
        let remember_server = desk_ref.workspace.login.remember_server;
        let generation = desk_ref.login_generation.bump();
        (
            server_url,
            username,
            password,
            remember_server,
            generation,
        )
    };
    let job_username = username.clone();
    sync_login_to_ui(app, &desk.borrow());
    spawn_erp(
        app.as_weak(),
        move || {
            let (client, session, stored) = crate::app_state::session::login_and_capture_session(
                &server_url, &job_username, &password,
            )?;
            if persist_session {
                let store = crate::app_state::KeyringSessionStore::new();
                let outcome = match stored {
                    Some(stored) => crate::app_state::save_stored_session(&store, &stored),
                    None => crate::app_state::delete_stored_session(&store)
                        .and(Err("ERP login did not return a session cookie".into())),
                };
                if let Err(error) = outcome {
                    eprintln!("khitmee-desktop: {error}");
                }
            }
            Ok(AuthenticatedSession::load(client, session))
        },
        move |app, result| {
            dispatch_workspace_async_message(
                &app,
                WorkspaceAsyncMessage::Login {
                    generation,
                    username,
                    remember_server,
                    result,
                },
            );
        },
    );
    Ok(())
}

pub(crate) fn attach_restored_session(app: &AppWindow, authenticated: AuthenticatedSession) {
    let context = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone());
    if let Some((state, desk)) = context {
        let AuthenticatedSession { client, session, boot } = authenticated;
        state.borrow_mut().frappe_boot = boot;
        {
            let mut desk_ref = desk.borrow_mut();
            desk_ref.workspace.login.username = session.user.clone();
            desk_ref.workspace.attach_authenticated_client(client, session);
            sync_login_to_ui(app, &desk_ref);
        }
        finish_authenticated_navigation(app, &state, &desk);
    }
}

fn resolve_desk_path(path: &str, state: &PilotState, desk: &FullDeskControllers) -> Option<Route> {
    let mut tables = desk.saved_route_tables.clone();
    for name in &state.frappe_doctypes {
        tables.insert_doctype(name);
    }
    for item in &desk.workspace.workspace.sidebar_items {
        tables.insert_workspace(&item.name);
    }
    if let Some(boot) = &state.frappe_boot {
        tables.extend_from_boot(boot);
    }
    crate::app_state::route_from_frappe_path(path, &tables)
}

pub(crate) fn open_desk_path(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    path: String,
) {
    if desk.workspace.client().is_none() {
        desk.pending_desk_path = Some(path);
    } else if let Some(route) = resolve_desk_path(&path, state, desk) {
        if route == Route::Counter(3) {
            state.invoice_detail_name = env::var("KHITMEE_INVOICE_NAME").unwrap_or_default().trim().to_owned();
        }
        load_desk_route(app, state, desk, route, true);
    }
}

fn load_desk_route(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    route: Route,
    load_workspace: bool,
) {
    if matches!(route, Route::Form { .. } | Route::NewForm { .. }) {
        state.frappe_current_document_payload = None;
        state.frappe_form_dirty = false;
        state.frappe_active_tab = 0;
        if matches!(&route, Route::Form { name, .. } if name.is_empty()) {
            state.frappe_current_document.clear();
        }
    }
    let reenter_counter = matches!(route, Route::Counter(_)) && desk.router.current() == &route;
    navigate_route(app, state, desk, route);
    let route = desk.router.current().clone();
    if reenter_counter {
        enter_counter_route(app, state, desk, &route);
    }
    if load_workspace || !matches!(route, Route::Home { .. }) {
        restore_route_context(app, state, desk, &route);
    }
    sync_route_sidebar(app, desk);
}

fn finish_authenticated_navigation(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    let route = {
        let mut state_ref = state.borrow_mut();
        let mut desk_ref = desk.borrow_mut();
        state_ref.erp_client = desk_ref.workspace.client().cloned();
        let pending_path = desk_ref.pending_desk_path.take();
        let legacy_route = desk_ref.pending_initial_route.take();
        pending_path
            .and_then(|path| resolve_desk_path(&path, &state_ref, &desk_ref))
            .or(legacy_route)
            .unwrap_or_else(|| Route::Home { workspace: String::new() })
    };
    let counter = matches!(route, Route::Counter(_));
    if counter {
        let _ = start_sidebar_async(app, desk);
    }
    {
        let mut state_ref = state.borrow_mut();
        let mut desk_ref = desk.borrow_mut();
        load_desk_route(app, &mut state_ref, &mut desk_ref, route, false);
        sync_workspace_to_ui(app, &desk_ref);
    }
    if !counter {
        let _ = start_sidebar_async(app, desk);
    }
}

fn start_sidebar_async(app: &AppWindow, desk: &Rc<RefCell<FullDeskControllers>>) -> Result<(), String> {
    let (client, generation) = {
        let mut desk_ref = desk.borrow_mut();
        let client = desk_ref.workspace.begin_load_sidebar()?;
        let generation = desk_ref.sidebar_generation.bump();
        desk_ref.sidebar_pending = true;
        (client, generation)
    };
    let (needs_boot, cached_items) = WORKSPACE_ASYNC_CONTEXT.with(|slot| {
        let slot = slot.borrow();
        let Some((state, _)) = slot.as_ref() else { return (true, Vec::new()) };
        let state = state.borrow();
        let items = state.frappe_boot.as_ref().and_then(|boot| boot.get("workspaces"))
            .map(parse_workspace_sidebar_items)
            .unwrap_or_default();
        (state.frappe_boot.is_none(), items)
    });
    sync_workspace_to_ui(app, &desk.borrow());
    spawn_erp(
        app.as_weak(),
        move || {
            ensure_authenticated_session(&client)?;
            let boot = needs_boot.then(|| khitmee_erp::views::retry_when_busy(|| client.app_html()).ok())
                .flatten()
                .and_then(|html| crate::frappe_core::boot::frappe_extract_boot(&html));
            let mut items = boot.as_ref().and_then(|boot| boot.get("workspaces"))
                .map(parse_workspace_sidebar_items)
                .unwrap_or(cached_items);
            if items.is_empty() {
                items = khitmee_erp::views::retry_when_busy(|| client.workspace_sidebar_items())
                    .map_err(|err| workspace_async_error(err.as_ref()))?;
            }
            Ok((items, boot))
        },
        move |app, result| {
            dispatch_workspace_async_message(
                &app,
                WorkspaceAsyncMessage::Sidebar { generation, result },
            );
        },
    );
    Ok(())
}

fn start_workspace_page_async(
    app: &AppWindow,
    desk: &Rc<RefCell<FullDeskControllers>>,
    workspace_name: &str,
) -> Result<(), String> {
    let (client, generation) = {
        let mut desk_ref = desk.borrow_mut();
        let client = desk_ref.workspace.begin_select_workspace()?;
        let generation = desk_ref.workspace_generation.bump();
        (client, generation)
    };
    let workspace_name = workspace_name.to_owned();
    sync_workspace_to_ui(app, &desk.borrow());
    spawn_erp(
        app.as_weak(),
        move || {
            ensure_authenticated_session(&client)?;
            client
                .workspace_desktop_page(&workspace_name)
                .map(|mut page| {
                    WorkspaceController::hydrate_workspace_page(&client, &mut page);
                    page
                })
                .map_err(|err| workspace_async_error(err.as_ref()))
        },
        move |app, result| {
            dispatch_workspace_async_message(
                &app,
                WorkspaceAsyncMessage::WorkspacePage { generation, result },
            );
        },
    );
    Ok(())
}

fn force_session_expired(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    crate::runtime::services::notifications::stop(app);
    app.set_frappe_form_busy(false);
    {
        let mut desk_ref = desk.borrow_mut();
        desk_ref.login_generation.bump();
        desk_ref.workspace_generation.bump();
        desk_ref.write.state.quick_entry.close();
        desk_ref.write.state.confirm_dialog.close();
        desk_ref
            .workspace
            .expire_local_session("Session expired, please sign in again");
        desk_ref.sidebar_pending = false;
        desk_ref.sidebar_generation.bump();
        sync_login_to_ui(app, &desk_ref);
        sync_workspace_to_ui(app, &desk_ref);
        sync_awesomebar_to_ui(app, &desk_ref);
        sync_write_dialogs_to_ui(app, &desk_ref);
    }
    let mut state_ref = state.borrow_mut();
    clear_counter_session(app, &mut state_ref);
    state_ref.erp_client = None;
    state_ref.frappe_list_preferences_doctype.clear();
    state_ref.frappe_boot = None;
    let mut desk_ref = desk.borrow_mut();
    if desk_ref.pending_desk_path.is_none() && !matches!(desk_ref.router.current(), Route::Login) {
        desk_ref.pending_initial_route = Some(desk_ref.router.current().clone());
    }
    navigate_route(app, &mut state_ref, &mut desk_ref, Route::Login);
}

fn handle_workspace_async_message(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
    message: WorkspaceAsyncMessage,
) {
    match message {
        WorkspaceAsyncMessage::Login {
            generation,
            username,
            remember_server,
            result,
        } => {
            let outcome = {
                let mut desk_ref = desk.borrow_mut();
                if !desk_ref.login_generation.is_current(generation) {
                    return;
                }
                let result = result.map(|authenticated| {
                    state.borrow_mut().frappe_boot = authenticated.boot;
                    (authenticated.client, authenticated.session)
                });
                let outcome = desk_ref
                    .workspace
                    .finish_login(result, &username, remember_server);
                sync_login_to_ui(app, &desk_ref);
                outcome
            };
            if outcome.is_ok() {
                finish_authenticated_navigation(app, state, desk);
            } else {
                app.set_current_screen(8);
            }
        }
        WorkspaceAsyncMessage::Sidebar { generation, result } => {
            let mut expired = false;
            let outcome = {
                let mut desk_ref = desk.borrow_mut();
                if !desk_ref.sidebar_generation.is_current(generation) {
                    return;
                }
                desk_ref.sidebar_pending = false;
                let result = match result {
                    Ok((items, boot)) => {
                        let mut state_ref = state.borrow_mut();
                        if let Some(boot) = boot {
                            state_ref.frappe_boot = Some(boot);
                        }
                        desk_services::install_boot(app, &mut desk_ref, state_ref.frappe_boot.as_ref());
                        Ok(items)
                    }
                    Err(err) => {
                        expired = err.session_expired;
                        Err(err.message)
                    }
                };
                if expired {
                    None
                } else {
                    let outcome = desk_ref.workspace.finish_load_sidebar(result);
                    sync_workspace_to_ui(app, &desk_ref);
                    Some(outcome)
                }
            };
            if expired {
                force_session_expired(app, state, desk);
                return;
            }
            if let Route::Counter(screen) = desk.borrow().router.current() {
                load_counter_route(app, &mut state.borrow_mut(), &desk.borrow(), *screen, false);
            }
            if outcome.is_some_and(|outcome| outcome.is_ok()) {
                let target = {
                    let state_ref = state.borrow();
                    let desk_ref = desk.borrow();
                    match desk_ref.router.current() {
                        Route::Home { workspace } if !workspace.is_empty() => workspace.clone(),
                        Route::Home { .. } => landing_workspace(
                            state_ref.frappe_boot.as_ref(),
                            &desk_ref.workspace.workspace.sidebar_items,
                        ),
                        _ => String::new(),
                    }
                };
                if target.is_empty() || start_workspace_page_async(app, desk, &target).is_err() {
                    desk_services::start_notifications(
                        app, &desk.borrow(), state.borrow().frappe_boot.as_ref(),
                    );
                }
            }
        }
        WorkspaceAsyncMessage::WorkspacePage { generation, result } => {
            let mut expired = false;
            {
                let mut desk_ref = desk.borrow_mut();
                if !desk_ref.workspace_generation.is_current(generation) {
                    return;
                }
                let result = match result {
                    Ok(page) => Ok(page),
                    Err(err) => {
                        expired = err.session_expired;
                        Err(err.message)
                    }
                };
                if !expired {
                    if desk_ref.workspace.finish_select_workspace(result).is_ok() {
                        let workspace = desk_ref.workspace.workspace.active_workspace.clone();
                        desk_services::record_recent_route(&mut desk_ref, Route::Home { workspace });
                    }
                    sync_workspace_to_ui(app, &desk_ref);
                    sync_awesomebar_to_ui(app, &desk_ref);
                }
            }
            if expired {
                force_session_expired(app, state, desk);
            } else {
                // Home and Notification Log share the bench's request pool.
                // Start maintenance after the first workspace load has settled.
                desk_services::start_notifications(
                    app, &desk.borrow(), state.borrow().frappe_boot.as_ref(),
                );
            }
        }
    }
}

fn dispatch_workspace_async_message(app: &AppWindow, message: WorkspaceAsyncMessage) {
    let context = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone());
    if let Some((state, desk)) = context {
        handle_workspace_async_message(app, &state, &desk, message);
    }
}

fn install_workspace_async_context(
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    WORKSPACE_ASYNC_CONTEXT.with(|slot| {
        *slot.borrow_mut() = Some((state.clone(), desk.clone()));
    });
}

pub(crate) fn spawn_form_operation<T: Send + 'static>(
    app: &AppWindow,
    desk: &FullDeskControllers,
    job: impl FnOnce() -> T + Send + 'static,
    complete: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) -> bool {
    if app.get_frappe_form_busy() {
        return false;
    }
    let route = desk.router.current().clone();
    let screen = app.get_current_screen();
    let session = desk.login_generation.current();
    app.set_frappe_form_busy(true);
    spawn_erp(app.as_weak(), job, move |app, result| {
        let context = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone());
        if let Some((state, desk)) = context {
            let mut desk = desk.borrow_mut();
            if !desk.login_generation.is_current(session) {
                return;
            }
            app.set_frappe_form_busy(false);
            if desk.router.current() == &route && app.get_current_screen() == screen {
                complete(&app, &mut state.borrow_mut(), &mut desk, result);
            }
        }
    });
    true
}

fn saved_form_session(
    app: &AppWindow,
    state: &PilotState,
    action: &str,
) -> Option<(ErpClient, String, String)> {
    let doctype = active_frappe_doctype(state);
    let document = &state.frappe_current_document;
    if document.is_empty() {
        show_frappe_form_error(app, action, "Open a saved document first.");
        return None;
    }
    let Some(client) = state.erp_client.clone() else {
        show_frappe_form_error(app, action, "ERP login failed.");
        return None;
    };
    Some((client, doctype.to_owned(), document.clone()))
}

pub(crate) fn open_frappe_list_document(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    name: SharedString,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let name = name.to_string();
    if name.is_empty() {
        return;
    }
    let Some(client) = state.erp_client.clone() else {
        app.set_frappe_list_error_message("Could not open document: ERP login failed.".into());
        return;
    };
    let request_doctype = doctype.clone();
    let request_name = name.clone();
    spawn_form_operation(
        app,
        desk,
        move || khitmee_erp::views::retry_when_busy(|| client.load_doc_with_info(&request_doctype, &request_name))
            .map_err(|error| friendly_message(error.as_ref())),
        move |app, state, desk, result| {
            if active_frappe_doctype(state) != doctype {
                return;
            }
            let bundle = match result {
                Ok(bundle) if bundle.doc.get("name").and_then(serde_json::Value::as_str) == Some(name.as_str())
                    && bundle.doc.get("doctype").and_then(serde_json::Value::as_str) == Some(doctype.as_str()) => bundle,
                Ok(_) => {
                    app.set_frappe_list_error_message("Could not open document: Desk returned a different document.".into());
                    return;
                }
                Err(error) => {
                    app.set_frappe_list_error_message(format!("Could not open {name}: {error}").into());
                    return;
                }
            };
            app.set_frappe_list_error_message("".into());
            navigate_route(app, state, desk, Route::Form {
                doctype,
                name: name.clone(),
            });
            state.frappe_active_tab = 0;
            state.frappe_form_dirty = false;
            state.frappe_current_document_payload = None;
            refresh_frappe_form_with_document(app, state, &name, Some(bundle.doc));
        },
    );
}

fn submit_frappe_form_comment(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    text: SharedString,
    from_panel: bool,
) {
    let Some((client, doctype, name)) = saved_form_session(app, state, "Comment") else {
        return;
    };
    let login = &desk.workspace.login;
    let Some(user) = login.logged_user.clone() else {
        show_frappe_form_error(app, "Comment", "ERP login failed.");
        return;
    };
    let display_name = login.user_display_name();
    let text = text.to_string();
    spawn_form_operation(
        app,
        desk,
        move || {
            let mut write = FrappeWriteController::new();
            let comment = write.submit_comment(&client, &doctype, &name, &text, &user, &display_name)?;
            Ok((name, comment))
        },
        move |app, state, desk, result: Result<_, String>| match result {
            Ok((name, comment)) => {
                desk.write.state.collaboration.comments.insert(0, comment);
                desk.write.state.collaboration.status_message = "Comment posted".to_owned();
                if from_panel {
                    app.set_comment_panel_comment_draft("".into());
                } else {
                    app.set_frappe_comment_draft("".into());
                }
                refresh_frappe_form(app, state, &name);
                app.set_frappe_banner_text("Comment posted".into());
                sync_write_dialogs_to_ui(app, desk);
            }
            Err(error) => show_frappe_form_error(app, "Comment", &error),
        },
    );
}

fn open_frappe_assignment_panel(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some((client, doctype, name)) = saved_form_session(app, state, "Assign") else {
        return;
    };
    spawn_form_operation(
        app,
        desk,
        move || {
            let mut write = FrappeWriteController::new();
            write.refresh_docinfo(&client, &doctype, &name)?;
            Ok(write.state.collaboration)
        },
        |app, _, desk, result: Result<_, String>| match result {
            Ok(collaboration) => {
                desk.write.state.collaboration = collaboration;
                sync_write_dialogs_to_ui(app, desk);
                app.set_comment_panel_tab(1);
                app.set_comment_panel_assign_user("".into());
                app.set_comment_panel_assign_desc(app.get_frappe_document_title());
                app.set_comment_panel_open(true);
            }
            Err(error) => show_frappe_form_error(app, "Assign", &error),
        },
    );
}

fn change_frappe_assignment(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    user: SharedString,
    description: Option<SharedString>,
) {
    let action = if description.is_some() { "Assign" } else { "Remove assignment" };
    let Some((client, doctype, name)) = saved_form_session(app, state, action) else {
        return;
    };
    let user = user.trim().to_owned();
    let assign_to_me = desk.workspace.login.logged_user.as_deref() == Some(user.as_str());
    let adding = description.is_some();
    let description = description.map(|value| value.to_string());
    let mut write = FrappeWriteController::new();
    write.state.collaboration = desk.write.state.collaboration.clone();
    spawn_form_operation(
        app,
        desk,
        move || {
            if let Some(description) = description {
                write.assign_form_user(&client, &doctype, &name, &user, &description, assign_to_me)?;
            } else {
                write.unassign_user(&client, &doctype, &name, &user)?;
            }
            Ok(write.state.collaboration)
        },
        move |app, _, desk, result: Result<_, String>| match result {
            Ok(collaboration) => {
                app.set_frappe_banner_text(collaboration.status_message.as_str().into());
                desk.write.state.collaboration = collaboration;
                if adding {
                    app.set_comment_panel_assign_user("".into());
                }
                sync_write_dialogs_to_ui(app, desk);
            }
            Err(error) => {
                show_frappe_form_error(app, action, &error);
                app.set_comment_panel_status(app.get_frappe_banner_text());
            }
        },
    );
}

pub fn sync_login_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    app.set_login_server_url(desk.workspace.login.server_url.clone().into());
    app.set_login_username(desk.workspace.login.username.clone().into());
    app.set_login_password(desk.workspace.login.password.clone().into());
    app.set_login_remember_server(desk.workspace.login.remember_server);
    app.set_login_error_message(desk.workspace.login.error_message.clone().into());
    app.set_login_busy(desk.workspace.login.busy);
}

fn sync_route_sidebar(app: &AppWindow, desk: &FullDeskControllers) {
    let route = desk.router.current();
    let target = match route {
        Route::Home { workspace } if !workspace.is_empty() => workspace.clone(),
        Route::Home { .. } => desk.workspace.workspace.active_workspace.clone(),
        Route::Counter(_) => route.format(),
        route if route_doctype(route).is_some() => app.get_frappe_active_workspace().to_string(),
        _ => String::new(),
    };
    let model = app.get_workspace_sidebar_items();
    let mut items: Vec<_> = (0..model.row_count())
        .filter_map(|index| model.row_data(index))
        .collect();
    let matches_exactly = |item: &WorkspaceSidebarEntry| {
        !target.is_empty()
            && (item.name.eq_ignore_ascii_case(&target) || item.label.eq_ignore_ascii_case(&target))
    };
    let selected = items.iter().position(matches_exactly).or_else(|| {
        items
            .iter()
            .position(|item| !target.is_empty() && item.module.eq_ignore_ascii_case(&target))
    });
    let mut changed = false;
    for (index, item) in items.iter_mut().enumerate() {
        let active = Some(index) == selected;
        changed |= item.active != active;
        item.active = active;
    }
    if changed {
        app.set_workspace_sidebar_items(slint_model(items));
    }
}

pub fn sync_workspace_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    let snap = desk.workspace.snapshot();
    app.set_workspace_title(snap.workspace_title.into());
    app.set_workspace_user_display(snap.user_display.into());
    app.set_workspace_server_display(snap.server_display.into());
    app.set_workspace_loading(snap.loading);
    app.set_workspace_error_message(snap.error_message.into());
    let mut sidebar_items: Vec<_> = snap.sidebar_items
            .into_iter()
            .map(|item| WorkspaceSidebarEntry {
                name: item.name.into(),
                label: item.label.into(),
                module: item.module.into(),
                icon: item.icon.into(),
                active: item.active,
                indent: item.indent,
            })
            .collect();
    if desk.workspace.client().is_some() {
        let after_home = sidebar_items.iter()
            .position(|item| item.name.eq_ignore_ascii_case("Home"))
            .map_or(0, |index| index + 1);
        sidebar_items.splice(after_home..after_home, (0..=4).map(|screen| {
            let route = Route::Counter(screen);
            WorkspaceSidebarEntry {
                name: route.format().into(),
                label: route.page_title().into(),
                module: "".into(),
                icon: if screen == 1 { "stock" } else { "selling" }.into(),
                active: false,
                indent: 0,
            }
        }));
    }
    app.set_workspace_sidebar_items(slint_model(sidebar_items));
    sync_route_sidebar(app, desk);
    app.set_workspace_shortcuts(slint_model(
        snap.shortcuts
            .into_iter()
            .map(|tile| WorkspaceShortcutTile {
                label: tile.label.into(),
                link_to: tile.link_to.into(),
                shortcut_type: tile.shortcut_type.into(),
                count_text: tile.count_text.into(),
                badge_theme: tile.badge_theme.into(),
                doc_view: tile.doc_view.into(),
                icon: tile.icon.into(),
            })
            .collect(),
    ));
    app.set_workspace_number_cards(slint_model(
        snap.number_cards
            .into_iter()
            .map(|card| WorkspaceNumberCardItem {
                name: card.name.into(),
                label: card.label.into(),
                value_text: card.value_text.into(),
                full_value_text: card.full_value_text.into(),
                subtitle: card.subtitle.into(),
                accent_theme: card.accent_theme.into(),
                document_type: card.document_type.into(),
                icon: card.icon.into(),
            })
            .collect(),
    ));
    app.set_workspace_link_groups(slint_model(
        snap.link_groups
            .into_iter()
            .map(|group| WorkspaceLinkCardGroup {
                title: group.title.into(),
                item_count: group.item_count,
            })
            .collect(),
    ));
    app.set_workspace_links(slint_model(
        snap.links
            .into_iter()
            .map(|link| WorkspaceLinkEntry {
                report_filters: link.report_filters.into(),
                group_index: link.group_index,
                row_index: link.row_index,
                label: link.label.into(),
                link_to: link.link_to.into(),
                link_type: link.link_type.into(),
                description: link.description.into(),
            })
            .collect(),
    ));
    app.set_workspace_charts(slint_model(
        snap.charts
            .into_iter()
            .map(|chart| WorkspaceChartCard {
                chart_name: chart.chart_name.into(),
                label: chart.label.into(),
                chart_type: chart.chart_type.into(),
                summary_text: chart.summary_text.into(),
                legend_text: chart.legend_text.into(),
                max_text: chart.max_text.into(),
                mid_text: chart.mid_text.into(),
                points: slint_model(
                    chart
                        .points
                        .into_iter()
                        .map(|point| WorkspaceChartPoint {
                            label: point.label.into(),
                            value_text: point.value_text.into(),
                            ratio: point.ratio,
                            show_label: point.show_label,
                        })
                        .collect(),
                ),
            })
            .collect(),
    ));
}

pub fn sync_awesomebar_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    app.set_awesomebar_query(desk.workspace.awesomebar.query.clone().into());
    app.set_awesomebar_searching(desk.workspace.awesomebar.searching);
    app.set_awesomebar_global_mode(desk.workspace.awesomebar.global_mode);
    app.set_awesomebar_selected_index(desk.workspace.awesomebar.selected_index as i32);
    app.set_awesomebar_items(slint_model(
        desk.workspace
            .awesomebar_view_models()
            .into_iter()
            .map(|item| AwesomebarItem {
                title: item.title.into(),
                subtitle: item.subtitle.into(),
                kind_label: item.kind_label.into(),
                route_type: item.route_type.into(),
                doctype: item.doctype.into(),
                target: item.target.into(),
                selected: item.selected,
            })
            .collect(),
    ));
    app.set_awesomebar_open(desk.workspace.awesomebar.open);
}

pub fn sync_report_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    let view = desk.report.project_view();
    app.set_report_name(view.report_name.into());
    app.set_report_type(view.report_type.into());
    app.set_report_meta_subtitle(view.meta_subtitle.into());
    app.set_report_is_loading(view.is_loading);
    app.set_report_error_message(view.error_message.into());
    app.set_report_status_message(view.status_message.into());
    app.set_report_skip_total_row(view.skip_total_row);
    app.set_report_sort_column_index(view.sort_column_index);
    app.set_report_sort_ascending(view.sort_ascending);
    app.set_report_filters(slint_model(
        view.filters
            .into_iter()
            .map(|f| ReportFilterItem {
                fieldname: f.fieldname.into(),
                label: f.label.into(),
                fieldtype: f.fieldtype.into(),
                value: f.value.into(),
                checked: f.checked,
                mandatory: f.mandatory,
                options_text: f.options_text.into(),
            })
            .collect(),
    ));
    app.set_report_summary_cards(slint_model(
        view.summary_cards
            .into_iter()
            .map(|c| ReportSummaryCard {
                label: c.label.into(),
                value_text: c.value_text.into(),
                indicator: c.indicator.into(),
            })
            .collect(),
    ));
    app.set_report_columns(slint_model(
        view.columns
            .into_iter()
            .map(|col| ReportGridColumn {
                fieldname: col.fieldname.into(),
                label: col.label.into(),
                numeric: col.numeric,
                width: col.width_px,
            })
            .collect(),
    ));
    app.set_report_rows(slint_model(
        view.rows
            .into_iter()
            .map(|r| ReportGridRow {
                row_index: r.row_index,
                indent: r.indent,
                is_total: r.is_total,
                bold: r.bold,
            })
            .collect(),
    ));
    app.set_report_cells(slint_model(
        view.cells
            .into_iter()
            .map(|c| ReportGridCell {
                row_index: c.row_index,
                column_index: c.column_index,
                text: c.text.into(),
                numeric: c.numeric,
                bold: c.bold,
                indent: c.indent,
                is_link: c.is_link,
                link_doctype: c.link_doctype.into(),
                link_name: c.link_name.into(),
            })
            .collect(),
    ));
    app.set_report_total_cells(slint_model(
        view.total_cells
            .into_iter()
            .map(|t| ReportTotalCell {
                column_index: t.column_index,
                text: t.text.into(),
                numeric: t.numeric,
            })
            .collect(),
    ));
}

fn dialog_field_to_slint(spec: &DialogFieldSpec) -> FrappeDialogField {
    FrappeDialogField {
        key: spec.key.clone().into(),
        label: spec.label.clone().into(),
        value: spec.value.clone().into(),
        fieldtype: spec.fieldtype.clone().into(),
        options: spec.options.clone().into(),
        required: spec.required,
        checked: spec.checked,
        read_only: spec.read_only,
        description: spec.description.clone().into(),
    }
}

pub fn sync_write_dialogs_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    let ws = &desk.write.state;
    app.set_link_popup_open(ws.link_popup.open);
    app.set_link_popup_doctype(ws.link_popup.target_doctype.clone().into());
    app.set_link_popup_label(ws.link_popup.field_label.clone().into());
    app.set_link_popup_query(ws.link_popup.query.clone().into());
    app.set_link_popup_selected_index(ws.link_popup.selected_index as i32);
    app.set_link_popup_loading(ws.link_popup.loading);
    app.set_link_popup_options(slint_model(
        ws.link_popup
            .options
            .iter()
            .map(|o| FrappeLinkOption {
                value: o.value.clone().into(),
                description: o.description.clone().into(),
            })
            .collect(),
    ));

    app.set_quick_entry_open(ws.quick_entry.open);
    app.set_quick_entry_doctype(ws.quick_entry.doctype.clone().into());
    app.set_quick_entry_error(ws.quick_entry.error_message.clone().into());
    app.set_quick_entry_busy(ws.quick_entry.busy);
    app.set_quick_entry_fields(slint_model(
        ws.quick_entry.fields.iter().map(dialog_field_to_slint).collect(),
    ));

    app.set_child_modal_open(ws.child_row_modal.open);
    app.set_child_modal_title(ws.child_row_modal.table_title.clone().into());
    app.set_child_modal_row_index(ws.child_row_modal.row_index as i32);
    app.set_child_modal_total_rows(ws.child_row_modal.total_rows as i32);
    app.set_child_modal_read_only(ws.child_row_modal.read_only);
    app.set_child_modal_fields(slint_model(
        ws.child_row_modal
            .fields
            .iter()
            .map(dialog_field_to_slint)
            .collect(),
    ));

    app.set_confirm_dialog_open(ws.confirm_dialog.open);
    let cancel = ws.confirm_dialog.kind == Some(ConfirmActionKind::Cancel);
    app.set_confirm_dialog_title(if cancel {
        "Confirm".into()
    } else {
        ws.confirm_dialog.title.clone().into()
    });
    app.set_confirm_dialog_message(ws.confirm_dialog.message.clone().into());
    app.set_confirm_dialog_confirm_label(if cancel {
        "Yes".into()
    } else {
        ws.confirm_dialog.confirm_label.clone().into()
    });
    app.set_confirm_dialog_cancel_label(if cancel { "No" } else { "Cancel" }.into());
    app.set_confirm_dialog_action_kind(
        ws.confirm_dialog
            .kind
            .map(|k| k.as_str())
            .unwrap_or("delete")
            .into(),
    );
    app.set_confirm_dialog_destructive(ws.confirm_dialog.destructive);
    app.set_confirm_dialog_busy(ws.confirm_dialog.busy);

    app.set_comment_panel_status(ws.collaboration.status_message.clone().into());
    app.set_comment_panel_busy(ws.collaboration.busy);
    app.set_comment_panel_comments(slint_model(
        ws.collaboration
            .comments
            .iter()
            .map(|c| FrappeCommentItem {
                name: c.name.clone().into(),
                author: c.owner.clone().into(),
                content: c.content.clone().into(),
                timestamp: c.creation.clone().into(),
            })
            .collect(),
    ));
    app.set_comment_panel_assignments(slint_model(
        ws.collaboration
            .assignments
            .iter()
            .map(|a| FrappeAssignmentItem {
                user: a.owner.clone().into(),
                status: a.status.clone().into(),
                description: a.description.clone().into(),
            })
            .collect(),
    ));
    app.set_comment_panel_attachments(slint_model(
        ws.collaboration
            .attachments
            .iter()
            .map(|a| FrappeAttachmentItem {
                name: a.name.clone().into(),
                file_name: a.file_name.clone().into(),
                file_url: a.file_url.clone().into(),
                size_text: CommentAssignState::format_file_size(a.file_size).into(),
                is_private: a.is_private,
            })
            .collect(),
    ));
}

pub fn sync_views_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    let v = &desk.views;
    app.set_frappe_doctype_title(v.active_doctype.clone().into());
    app.set_frappe_active_view(v.active_view.as_str().into());
    app.set_dashboard_status_message(v.dashboard.status_message.clone().into());
    app.set_dashboard_loading(v.dashboard.loading);
    app.set_dashboard_number_cards(slint_model(
        v.dashboard
            .number_cards
            .iter()
            .map(|c| FrappeNumberCard {
                name: c.id.clone().into(),
                label: c.label.clone().into(),
                value: c.value.clone().into(),
                subtitle: c.subtitle.clone().into(),
                trend: c.trend.clone().into(),
                trend_positive: c.trend_positive,
                accent_index: c.accent_index,
            })
            .collect(),
    ));
    app.set_dashboard_chart_cards(slint_model(
        v.dashboard
            .chart_cards
            .iter()
            .map(|c| FrappeChartCard {
                document_name: c.document_name.clone().into(),
                name: c.name.clone().into(),
                title: c.title.clone().into(),
                chart_type: c.chart_type.clone().into(),
                timespan: c.timespan.clone().into(),
                interval: c.interval.clone().into(),
                from_date: c.from_date.clone().into(),
                to_date: c.to_date.clone().into(),
                subtitle: c.subtitle.clone().into(),
                total_text: c.total_text.clone().into(),
                points: slint_model(
                    c.points
                        .iter()
                        .map(|p| FrappeChartPoint {
                            label: p.label.clone().into(),
                            value_text: p.value_text.clone().into(),
                            ratio: p.ratio,
                            color_index: p.color_index,
                        })
                        .collect(),
                ),
            })
            .collect(),
    ));

    app.set_kanban_filter_fields(slint_model(v.kanban.standard_filter_fields()
        .map(|(key, label, value)| FrappeKanbanFilter { key: key.into(), label: label.into(), value: value.into() })
        .collect()));
    app.set_kanban_boards(slint_model(
        v.kanban
            .boards
            .iter()
            .map(|b| SharedString::from(b.name.as_str()))
            .collect(),
    ));
    app.set_kanban_active_board(v.kanban.active_board_name.clone().into());
    app.set_kanban_status_message(v.kanban.status_message.clone().into());
    app.set_kanban_loading(v.kanban.loading);
    app.set_kanban_columns(slint_model(
        v.kanban
            .columns
            .iter()
            .map(|col| FrappeKanbanColumn {
                name: col.name.clone().into(),
                title: col.title.clone().into(),
                indicator: col.indicator.clone().into(),
                count_text: col.count_text.clone().into(),
                cards: slint_model(
                    col.cards
                        .iter()
                        .map(|card| FrappeKanbanCard {
                            name: card.name.clone().into(),
                            title: card.title.clone().into(),
                            subtitle: card.subtitle.clone().into(),
                            meta: card.meta.clone().into(),
                            badge: card.badge.clone().into(),
                            badge_theme: card.badge_theme.clone().into(),
                            column_name: card.column_name.clone().into(),
                            can_move_left: card.can_move_left,
                            can_move_right: card.can_move_right,
                            left_column: card.left_column.clone().into(),
                            right_column: card.right_column.clone().into(),
                        })
                        .collect(),
                ),
            })
            .collect(),
    ));

    app.set_calendar_period_label(v.calendar.period_label.clone().into());
    app.set_calendar_view_mode(v.calendar.mode.as_str().into());
    app.set_calendar_status_message(v.calendar.status_message.clone().into());
    app.set_calendar_loading(v.calendar.loading);
    app.set_calendar_cells(slint_model(
        v.calendar
            .cells
            .iter()
            .map(|cell| FrappeCalendarCell {
                date_iso: cell.date_iso.clone().into(),
                day_number: cell.day_number.clone().into(),
                in_current_month: cell.in_current_month,
                is_today: cell.is_today,
                row: cell.row,
                col: cell.col,
                overflow_text: cell.overflow_text.clone().into(),
                events: slint_model(
                    cell.events
                        .iter()
                        .map(|ev| FrappeCalendarEventPill {
                            id: ev.id.clone().into(),
                            title: ev.title.clone().into(),
                            time_label: ev.time_label.clone().into(),
                            color_theme: ev.color_theme.clone().into(),
                        })
                        .collect(),
                ),
            })
            .collect(),
    ));

    if matches!(desk.router.current(), Route::Print { .. }) {
        if let Some((_, breadcrumb)) = v.print_preview.breadcrumb.split_once(" / ") {
            app.set_shell_breadcrumb(breadcrumb.into());
        }
    }
    app.set_print_formats(slint_model(
        v.print_preview
            .print_formats
            .iter()
            .map(|f| SharedString::from(f.name.as_str()))
            .collect(),
    ));
    app.set_print_active_format(v.print_preview.active_print_format.clone().into());
    app.set_print_include_letterhead(v.print_preview.include_letterhead);
    app.set_print_letterheads(slint_model(
        v.print_preview
            .letterheads
            .iter()
            .map(|lh| SharedString::from(lh.name.as_str()))
            .collect(),
    ));
    app.set_print_active_letterhead(v.print_preview.active_letterhead.clone().into());
    app.set_print_status_message(v.print_preview.status_message.clone().into());
    app.set_print_status_is_error(v.print_preview.status_is_error);
    app.set_print_loading(v.print_preview.loading);
    app.set_print_preview_blocks(slint_model(
        v.print_preview
            .preview_blocks
            .iter()
            .map(|b| FrappePrintBlock {
                kind: b.kind.clone().into(),
                label: b.label.clone().into(),
                text: b.text.clone().into(),
                secondary: b.secondary.clone().into(),
                col1: b.col1.clone().into(),
                col2: b.col2.clone().into(),
                col3: b.col3.clone().into(),
                col4: b.col4.clone().into(),
            })
            .collect(),
    ));
}

fn select_or_push_doctype(state: &mut PilotState, doctype: &str) {
    let normalized = if doctype.trim().is_empty() {
        configured_doctype_override().unwrap_or_else(|| DEFAULT_FRAPPE_DOCTYPE.to_owned())
    } else {
        doctype.trim().to_owned()
    };
    if let Some(idx) = state.frappe_doctypes.iter().position(|d| d == &normalized) {
        state.frappe_active_doctype = idx;
    } else {
        state.frappe_doctypes.push(normalized);
        state.frappe_active_doctype = state.frappe_doctypes.len() - 1;
    }
    state.frappe_filter.clear();
    state.frappe_filters.clear();
    state.frappe_filter_signature.clear();
}

fn parse_route_filters(doctype: &str, raw: &str) -> Option<Vec<serde_json::Value>> {
    let rows = serde_json::from_str::<Vec<Vec<serde_json::Value>>>(raw).ok()?;
    rows.into_iter()
        .map(|mut row| {
            if row.len() == 3 {
                row.insert(0, doctype.into());
            }
            if row.len() == 4 && row[..3].iter().all(serde_json::Value::is_string) {
                Some(serde_json::Value::Array(row))
            } else {
                None
            }
        })
        .collect()
}

fn clear_list_route_filters(state: &mut PilotState, desk: &mut FullDeskControllers) {
    state.frappe_list_route_filters = None;
    desk.list_route_filters = None;
}

fn apply_list_route_filters(
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    filters: Vec<serde_json::Value>,
) {
    state.frappe_list_route_filters = Some(filters.clone());
    desk.list_route_filters = Some(filters);
}

fn open_filtered_list(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: &str,
    filters: Vec<serde_json::Value>,
) {
    navigate_route(app, state, desk, Route::List { doctype: doctype.to_owned() });
    state.frappe_filter.clear();
    state.frappe_filters.clear();
    state.frappe_limit = state.frappe_page_size;
    apply_list_route_filters(state, desk, filters);
    refresh_frappe_list(app, state);
    sync_route_sidebar(app, desk);
}

pub fn dispatch_navigation_target(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    target: WorkspaceNavigationTarget,
) {
    match target {
        WorkspaceNavigationTarget::Workspace { name } => {
            let _ = desk.workspace.select_workspace(&name);
            sync_workspace_to_ui(app, desk);
            navigate_route(app, state, desk, Route::Home { workspace: name });
        }
        WorkspaceNavigationTarget::DocTypeList { doctype, view } => {
            desk.active_doctype = doctype.clone();
            select_or_push_doctype(state, &doctype);
            match view.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("tree") => {
                    navigate_frappe_browser(app, state, desk);
                }
                Some("report") => {
                    let route = Route::ListReport { doctype };
                    navigate_route(app, state, desk, route.clone());
                    restore_route_context(app, state, desk, &route);
                }
                Some("dashboard") => navigate_view_route(app, state, desk, Route::Dashboard { doctype }),
                Some("kanban") => navigate_view_route(app, state, desk, Route::Kanban { doctype, board: String::new() }),
                Some("calendar") => navigate_view_route(app, state, desk, Route::Calendar { doctype }),
                Some("new") => {
                    let route = Route::NewForm { doctype };
                    navigate_route(app, state, desk, route.clone());
                    state.frappe_active_tab = 0;
                    restore_route_context(app, state, desk, &route);
                }
                _ => {
                    navigate_frappe_browser(app, state, desk);
                }
            }
        }
        WorkspaceNavigationTarget::DocTypeTree { doctype } => {
            desk.active_doctype = doctype.clone();
            select_or_push_doctype(state, &doctype);
            refresh_frappe_list(app, state);
            navigate_route(app, state, desk, Route::Tree { doctype });
        }
        WorkspaceNavigationTarget::DocumentForm { doctype, name } => {
            let route = Route::Form { doctype, name };
            if desk.router.current() != &route {
                navigate_route(app, state, desk, route.clone());
                state.frappe_active_tab = 0;
            }
            state.frappe_form_dirty = false;
            restore_route_context(app, state, desk, &route);
        }
        WorkspaceNavigationTarget::Report { report_name } => {
            if let Some(client) = active_client(state, desk) {
                let _ = desk.report.open_query_report(&client, &report_name);
                sync_report_to_ui(app, desk);
            }
            navigate_route(app, state, desk, Route::Report { name: report_name });
        }
        WorkspaceNavigationTarget::Dashboard { dashboard_name } => {
            navigate_view_route(app, state, desk, Route::Dashboard { doctype: dashboard_name });
        }
        WorkspaceNavigationTarget::Page { page_name } => {
            let route = Route::parse(&page_name)
                .ok()
                .filter(|route| matches!(route, Route::Counter(_)))
                .unwrap_or_else(|| Route::Page { page: page_name.clone() }.canonicalize());
            if matches!(route, Route::Counter(_)) {
                navigate_route(app, state, desk, route);
            } else {
                app.set_status_text(format!("Page navigation: {page_name}").into());
            }
        }
        WorkspaceNavigationTarget::ExternalUrl { url } => {
            if let Ok(route @ Route::Counter(_)) = Route::parse(&url) {
                navigate_route(app, state, desk, route);
            } else {
                app.set_status_text(format!("External URL: {url}").into());
            }
        }
    }
}

pub fn resolve_initial_screen_and_bootstrap(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) -> (i32, bool) {
    install_workspace_async_context(state, desk);
    let explicit = env::var("KHITMEE_INITIAL_SCREEN").ok();
    let has_warehouse = env::var("KHITMEE_ERP_WAREHOUSE").is_ok();
    let env_url = env::var("KHITMEE_ERP_URL").ok().filter(|s| !s.trim().is_empty());
    let env_user = env::var("KHITMEE_ERP_USER")
        .or_else(|_| env::var("KHITMEE_ERP_USERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty());
    let env_pass = env::var("KHITMEE_ERP_PASS")
        .or_else(|_| env::var("KHITMEE_ERP_PASSWORD"))
        .ok()
        .filter(|s| !s.trim().is_empty());

    let mut screen = match explicit.as_deref() {
        Some("sales") | Some("0") => 0,
        Some("stock-transfer") | Some("transfer") | Some("1") => 1,
        Some("invoice-list") | Some("invoices") | Some("2") => 2,
        Some("invoice-detail") | Some("invoice") | Some("3") => 3,
        Some("item-search") | Some("4") => 4,
        Some("frappe-list") | Some("5") => 5,
        Some("frappe-form") | Some("6") => 6,
        Some("frappe-tree") | Some("7") => 7,
        Some("login") | Some("frappe-login") | Some("8") => 8,
        Some("workspace") | Some("frappe-workspace") | Some("home") | Some("9") => 9,
        Some("report") | Some("frappe-report") | Some("10") => 10,
        Some("dashboard") | Some("frappe-dashboard") | Some("11") => 11,
        Some("kanban") | Some("frappe-kanban") | Some("12") => 12,
        Some("calendar") | Some("frappe-calendar") | Some("13") => 13,
        Some("print") | Some("frappe-print") | Some("14") => 14,
        None => {
            if has_warehouse {
                0
            } else if env_user.is_some() && env_pass.is_some() {
                9
            } else {
                8
            }
        }
        _ => 0,
    };

    let requested_counter = Route::from_screen_id(screen)
        .filter(|route| matches!(route, Route::Counter(_)));
    let mut auto_login_pending = false;
    {
        let mut desk_ref = desk.borrow_mut();
        if let Some(url) = env_url.clone() {
            desk_ref.workspace.login.server_url = url;
        }
        if let Some(user) = env_user.clone() {
            desk_ref.workspace.login.username = user;
        }
        if let Some(pass) = env_pass.clone() {
            desk_ref.workspace.login.password = pass;
        }

        if Route::from_screen_id(screen).is_some_and(|route| route.uses_shell()) {
            let state_ref = state.borrow();
            // Do not perform the ERP login synchronously here: resolve_initial_screen runs before
            // the first Slint window is shown, so a blocking login directly consumes the shell's
            // cold-start budget. The async login completion restores pending_initial_route below.
            if let Some(client) = state_ref.erp_client.clone() {
                let server = desk_ref.workspace.login.server_url.clone();
                let user = desk_ref.workspace.login.username.clone();
                desk_ref.workspace.attach_authenticated_client(
                    client,
                    SessionInfo {
                        base_url: server,
                        user: if user.is_empty() {
                            "Administrator".into()
                        } else {
                            user
                        },
                        full_name: None,
                        authenticated: true,
                    },
                );
            } else if env_user.is_some() && env_pass.is_some() {
                auto_login_pending = true;
            }
            // Never render the desk as an anonymous "Guest" with empty data: if auto-login
            // is not in flight and no client exists, land on the login screen.
            if desk_ref.workspace.client().is_none() && !auto_login_pending {
                if desk_ref.workspace.login.error_message.is_empty() {
                    desk_ref.workspace.login.error_message =
                        "Sign in to load ERPNext data".to_owned();
                }
                screen = 8;
            }
        }

        sync_login_to_ui(app, &desk_ref);
        sync_workspace_to_ui(app, &desk_ref);
        sync_awesomebar_to_ui(app, &desk_ref);
        sync_report_to_ui(app, &desk_ref);
        sync_write_dialogs_to_ui(app, &desk_ref);
        sync_views_to_ui(app, &desk_ref);
    }

    if Route::from_screen_id(screen).is_some_and(|route| route.uses_shell())
        && desk.borrow().workspace.client().is_some()
    {
        let _ = start_sidebar_async(app, desk);
    }

    let mut state_ref = state.borrow_mut();
    let mut desk_ref = desk.borrow_mut();
    if Route::is_frappe_screen(screen) {
        let current = active_frappe_doctype(&state_ref).to_owned();
        let configured = configured_doctype_override();
        let chosen = choose_context_doctype(screen, &current, configured.as_deref());
        select_or_push_doctype(&mut state_ref, &chosen);
        desk_ref.active_doctype = chosen.clone();
        desk_ref.views.active_doctype = chosen;
    }
    if !auto_login_pending {
        match screen {
            6 => {
                let doctype = active_frappe_doctype(&state_ref).to_owned();
                let client = active_client(&mut state_ref, &desk_ref);
                let docname = configured_document_override()
                    .or_else(|| {
                        let current = state_ref.frappe_current_document.trim().to_owned();
                        (!current.is_empty()).then_some(current)
                    })
                    .or_else(|| {
                        client
                            .as_ref()
                            .and_then(|client| latest_document(client, &doctype))
                    })
                    .unwrap_or_default();
                state_ref.frappe_current_document = docname.clone();
                desk_ref.active_document = docname;
            }
            9 => {}
            14 => {
                desk_ref.active_document = configured_document_override()
                    .unwrap_or_else(|| state_ref.frappe_current_document.clone());
            }
            _ => {}
        }
    }

    let initial_route = if screen == 10 {
        startup_report_route(
            explicit.as_deref(),
            configured_doctype_override(),
            named_report_override(),
        )
    } else if screen == 6 && auto_login_pending {
        Route::Form {
            doctype: active_frappe_doctype(&state_ref).to_owned(),
            name: configured_document_override().unwrap_or_default(),
        }
    } else {
        route_for_screen(screen, &state_ref, &desk_ref)
    };
    if desk_ref.workspace.client().is_none() && desk_ref.pending_initial_route.is_none() {
        desk_ref.pending_initial_route = requested_counter.or_else(|| {
            auto_login_pending.then(|| initial_route.clone())
        });
    }
    desk_ref.router = Router::new(initial_route.clone());
    if !auto_login_pending && matches!(screen, 10..=14) {
        restore_route_context(app, &mut state_ref, &mut desk_ref, &initial_route);
    }

    (screen, auto_login_pending)
}

pub(crate) fn start_automatic_login(app: &AppWindow, desk: &Rc<RefCell<FullDeskControllers>>) {
    if start_login_async(app, desk, false).is_err() {
        sync_login_to_ui(app, &desk.borrow());
        apply_router_route(app, &Route::Login, false, false);
    }
}

fn adjacent_document_name(
    client: &ErpClient,
    state: &PilotState,
    doctype: &str,
    current: &str,
    delta: isize,
) -> Option<String> {
    let order_by = if state.frappe_sort_field.is_empty() {
        "modified desc".to_owned()
    } else {
        format!(
            "{} {}",
            state.frappe_sort_field,
            if state.frappe_sort_ascending { "asc" } else { "desc" }
        )
    };
    let payload = client
        .document_list(doctype, &[], &[], 0, 100, &order_by)
        .ok()?;
    let keys = payload.get("keys")?.as_array()?;
    let name_pos = keys.iter().position(|key| {
        key.as_str().is_some_and(|key| normalized_report_key(key) == "name")
    })?;
    let names = payload
        .get("values")?
        .as_array()?
        .iter()
        .filter_map(|row| row.as_array()?.get(name_pos)?.as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    if names.is_empty() {
        return None;
    }
    if current.trim().is_empty() {
        return names.first().cloned();
    }
    let index = names.iter().position(|name| name == current)?;
    let target = index as isize + delta;
    if target < 0 || target >= names.len() as isize {
        None
    } else {
        names.get(target as usize).cloned()
    }
}

pub fn bind_full_desk_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    desk_services::bind(app, state, desk);
    app.on_shell_navigate_back({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            navigate_router_history(&app, &mut state_ref, &mut desk_ref, false);
        }
    });
    app.on_shell_doctype_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if let Some(doctype) = route_doctype(desk.router.current()).map(str::to_owned) {
                dispatch_navigation_target(&app, &mut state, &mut desk,
                    WorkspaceNavigationTarget::DocTypeList { doctype, view: None });
            }
        }
    });
    app.on_shell_navigate_forward({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            navigate_router_history(&app, &mut state_ref, &mut desk_ref, true);
        }
    });
    app.on_shell_open_desk({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let target = {
                let mut state_ref = state.borrow_mut();
                let mut desk_ref = desk.borrow_mut();
                navigate_route(
                    &app,
                    &mut state_ref,
                    &mut desk_ref,
                    Route::Home { workspace: String::new() },
                );
                landing_workspace(
                    state_ref.frappe_boot.as_ref(),
                    &desk_ref.workspace.workspace.sidebar_items,
                )
            };
            if !target.is_empty() {
                let _ = start_workspace_page_async(&app, &desk, &target);
            }
        }
    });

    app.on_frappe_link_opened({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |doctype, name| {
            dispatch_navigation_target(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(),
                WorkspaceNavigationTarget::DocumentForm { doctype: doctype.to_string(), name: name.to_string() });
        }
    });
    app.on_frappe_section_toggled({
        let app = app.as_weak();
        let state = state.clone();
        move |key| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let key = key.to_string();
            if let Some(index) = state_ref.frappe_collapsed_sections.iter().position(|item| item == &key) {
                state_ref.frappe_collapsed_sections.remove(index);
            } else {
                state_ref.frappe_collapsed_sections.push(key);
            }
            let document_name = state_ref.frappe_current_document.clone();
            refresh_frappe_form(&app, &mut state_ref, &document_name);
        }
    });
    app.on_frappe_tag_added({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |tag| change_frappe_form_tag(&app.unwrap(), &state.borrow(), &desk.borrow(), tag.as_str(), true)
    });
    app.on_frappe_tag_removed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |tag| {
            change_frappe_form_tag(&app.unwrap(), &state.borrow(), &desk.borrow(), tag.as_str(), false);
        }
    });
    app.on_frappe_comment_submitted({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |text| submit_frappe_form_comment(&app.unwrap(), &state.borrow(), &desk.borrow(), text, false)
    });
    app.on_frappe_comment_deleted({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| delete_frappe_form_comment(&app.unwrap(), &state.borrow(), &desk.borrow(), name.as_str())
    });
    app.on_frappe_assignment_requested({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || open_frappe_assignment_panel(&app.unwrap(), &state.borrow(), &desk.borrow())
    });
    app.on_frappe_previous_document({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let current = state_ref.frappe_current_document.clone();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                if let Some(target) = adjacent_document_name(&client, &state_ref, &doctype, &current, -1) {
                    dispatch_navigation_target(
                        &app, &mut state_ref, &mut desk_ref,
                        WorkspaceNavigationTarget::DocumentForm { doctype, name: target },
                    );
                } else {
                    app.set_status_text("No previous document".into());
                }
            }
        }
    });
    app.on_frappe_next_document({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let current = state_ref.frappe_current_document.clone();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                if let Some(target) = adjacent_document_name(&client, &state_ref, &doctype, &current, 1) {
                    dispatch_navigation_target(
                        &app, &mut state_ref, &mut desk_ref,
                        WorkspaceNavigationTarget::DocumentForm { doctype, name: target },
                    );
                } else {
                    app.set_status_text("No next document".into());
                }
            }
        }
    });
    app.on_frappe_action_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |action| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let docname = state_ref.frappe_current_document.clone();
            match action.as_str() {
                "Delete" => desk_ref.write.request_confirm(ConfirmActionKind::Delete, &doctype, &docname),
                "Cancel" => desk_ref.write.request_confirm(ConfirmActionKind::Cancel, &doctype, &docname),
                "Amend" => desk_ref.write.request_confirm(ConfirmActionKind::Amend, &doctype, &docname),
                "Duplicate" => {
                    if let Some(document) = state_ref.frappe_current_document_payload.clone() {
                        let meta = state_ref.frappe_metadata.get(&doctype).cloned();
                        let duplicate = desk_ref.write.prepare_duplicate_doc(&document, meta.as_ref());
                        state_ref.frappe_current_document_payload = Some(duplicate);
                        state_ref.frappe_current_document.clear();
                        state_ref.frappe_form_dirty = true;
                        refresh_frappe_form(&app, &mut state_ref, "");
                        navigate_route(&app, &mut state_ref, &mut desk_ref, Route::NewForm { doctype });
                    }
                }
                "Print" => {
                    if !docname.is_empty() {
                        navigate_view_route(&app, &mut state_ref, &mut desk_ref,
                            Route::Print { doctype, name: docname, format: String::new() });
                    }
                }
                _ => {}
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });

    // --- Shard 1: Login ---
    app.on_login_server_url_edited({
        let desk = desk.clone();
        move |val| {
            desk.borrow_mut().workspace.login.server_url = val.to_string();
        }
    });
    app.on_login_username_edited({
        let desk = desk.clone();
        move |val| {
            desk.borrow_mut().workspace.login.username = val.to_string();
        }
    });
    app.on_login_password_edited({
        let desk = desk.clone();
        move |val| {
            desk.borrow_mut().workspace.login.password = val.to_string();
        }
    });
    app.on_login_remember_toggled({
        let desk = desk.clone();
        move |val| {
            desk.borrow_mut().workspace.login.remember_server = val;
        }
    });
    app.on_login_submitted({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            {
                let mut desk_ref = desk.borrow_mut();
                desk_ref.workspace.login.server_url = app.get_login_server_url().to_string();
                desk_ref.workspace.login.username = app.get_login_username().to_string();
                desk_ref.workspace.login.password = app.get_login_password().to_string();
                desk_ref.workspace.login.remember_server = app.get_login_remember_server();
            }
            if start_login_async(&app, &desk, true).is_err() {
                sync_login_to_ui(&app, &desk.borrow());
            }
        }
    });

    // --- Shard 1: Workspace & Awesomebar ---
    app.on_workspace_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            if let Ok(route @ Route::Counter(_)) = Route::parse(name.as_str()) {
                navigate_route(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), route);
                return;
            }
            // Like the web Desk sidebar: selecting a workspace navigates to /app/<workspace>
            // from any screen (list, form, report...), then its page loads in the background.
            {
                let mut state_ref = state.borrow_mut();
                let mut desk_ref = desk.borrow_mut();
                navigate_route(
                    &app,
                    &mut state_ref,
                    &mut desk_ref,
                    Route::Home {
                        workspace: name.to_string(),
                    },
                );
            }
            let _ = start_workspace_page_async(&app, &desk, name.as_str());
        }
    });
    app.on_workspace_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let route = desk.borrow().router.current().clone();
            match &route {
                Route::Home { workspace } => {
                    let target = if workspace.is_empty() {
                        let desk_ref = desk.borrow();
                        landing_workspace(
                            state.borrow().frappe_boot.as_ref(),
                            &desk_ref.workspace.workspace.sidebar_items,
                        )
                    } else {
                        workspace.clone()
                    };
                    if !target.is_empty() {
                        let _ = start_workspace_page_async(&app, &desk, &target);
                    }
                }
                Route::Counter(screen) => {
                    load_counter_route(&app, &mut state.borrow_mut(), &desk.borrow(), *screen, true);
                }
                Route::Report { .. } | Route::ListReport { .. } => {
                    let mut state_ref = state.borrow_mut();
                    let mut desk_ref = desk.borrow_mut();
                    if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                        let _ = desk_ref.report.run_active_report(&client, false);
                        sync_report_to_ui(&app, &desk_ref);
                    }
                }
                Route::NewForm { .. } => {
                    refresh_frappe_form(&app, &mut state.borrow_mut(), "");
                }
                _ => {
                    let mut state_ref = state.borrow_mut();
                    let mut desk_ref = desk.borrow_mut();
                    restore_route_context(&app, &mut state_ref, &mut desk_ref, &route);
                    sync_route_sidebar(&app, &desk_ref);
                }
            }
        }
    });
    app.on_workspace_logout_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            crate::runtime::services::notifications::stop(&app);
            app.set_frappe_form_busy(false);
            let mut desk_ref = desk.borrow_mut();
            desk_ref.login_generation.bump();
            desk_ref.workspace_generation.bump();
            desk_ref.write.state.quick_entry.close();
            desk_ref.write.state.confirm_dialog.close();
            if let Err(error) = crate::app_state::delete_stored_session(&crate::app_state::KeyringSessionStore::new()) {
                app.set_status_text(error.into());
            }
            let _ = desk_ref.workspace.logout();
            desk_ref.sidebar_pending = false;
            desk_ref.sidebar_generation.bump();
            sync_login_to_ui(&app, &desk_ref);
            sync_awesomebar_to_ui(&app, &desk_ref);
            sync_write_dialogs_to_ui(&app, &desk_ref);
            let mut state_ref = state.borrow_mut();
            clear_counter_session(&app, &mut state_ref);
            state_ref.erp_client = None;
            state_ref.frappe_boot = None;
            state_ref.frappe_list_preferences_doctype.clear();
            navigate_route(&app, &mut state_ref, &mut desk_ref, Route::Login);
        }
    });
    app.on_workspace_shortcut_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |index, shortcut_type, link_to, doc_view| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let target = desk_ref.workspace.handle_shortcut_click(
                shortcut_type.as_str(),
                link_to.as_str(),
                doc_view.as_str(),
            );
            if let WorkspaceNavigationTarget::DocTypeList { doctype, view } = &target {
                let is_list = view.as_deref().is_none_or(|view| view.eq_ignore_ascii_case("list"));
                let filters = desk_ref.workspace.workspace.current_page.as_ref().and_then(|page| {
                    if !is_list {
                        return None;
                    }
                    let shortcut = page.shortcuts.get(usize::try_from(index).ok()?)?;
                    parse_route_filters(doctype, &shortcut.stats_filter)
                });
                if let Some(filters) = filters {
                    open_filtered_list(&app, &mut state_ref, &mut desk_ref, doctype, filters);
                    return;
                }
            }
            dispatch_navigation_target(&app, &mut state_ref, &mut desk_ref, target);
        }
    });
    app.on_workspace_link_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |link_type, link_to, report_filters| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let target = desk_ref
                .workspace
                .handle_link_click(link_type.as_str(), link_to.as_str());
            if let WorkspaceNavigationTarget::Report { report_name } = &target {
                if let Ok(filters) = serde_json::from_str(report_filters.as_str()) {
                    if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                        let _ = desk_ref.report.open_query_report_with_filters(&client, report_name, &filters);
                        sync_report_to_ui(&app, &desk_ref);
                    }
                    navigate_route(&app, &mut state_ref, &mut desk_ref, Route::Report { name: report_name.clone() });
                    return;
                }
            }
            dispatch_navigation_target(&app, &mut state_ref, &mut desk_ref, target);
        }
    });
    app.on_workspace_number_card_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name, doctype| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let target = desk_ref
                .workspace
                .handle_number_card_click(name.as_str(), doctype.as_str());
            if let WorkspaceNavigationTarget::DocTypeList { doctype, .. } = &target {
                let filters = desk_ref.workspace.workspace.current_page.as_ref().and_then(|page| {
                    let card = page.number_cards.iter().find(|card| card.name == name.as_str())?;
                    if card.filters_json.trim().is_empty() {
                        Some(Vec::new())
                    } else {
                        parse_route_filters(doctype, &card.filters_json)
                    }
                });
                if let Some(filters) = filters {
                    open_filtered_list(&app, &mut state_ref, &mut desk_ref, doctype, filters);
                    return;
                }
            }
            dispatch_navigation_target(&app, &mut state_ref, &mut desk_ref, target);
        }
    });
    app.on_workspace_chart_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |chart_name| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let target = desk_ref.workspace.handle_chart_click(chart_name.as_str());
            dispatch_navigation_target(&app, &mut state_ref, &mut desk_ref, target);
        }
    });
    // --- Shard 2: Reports ---
    app.on_report_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.report.run_active_report(&client, true);
                sync_report_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_report_run_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.report.run_active_report(&client, false);
                sync_report_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_report_clear_filters_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.clear_filters();
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_filter_edited({
        let app = app.as_weak();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.set_filter_value(key.as_str(), val.to_string());
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_filter_accepted({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.set_filter_value(key.as_str(), val.to_string());
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.report.run_active_report(&client, false);
            }
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_filter_toggled({
        let app = app.as_weak();
        let desk = desk.clone();
        move |key, checked| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.toggle_filter_check(key.as_str(), checked);
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_filter_select_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        move |key| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            let _ = desk_ref.report.cycle_select_filter(key.as_str());
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_sort_column({
        let app = app.as_weak();
        let desk = desk.clone();
        move |col_idx| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if col_idx >= 0 {
                desk_ref.report.toggle_sort(col_idx as usize);
                sync_report_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_report_export_csv_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            let result = desk_ref.report.export_current(ExportFormat::Csv, None);
            desk_writes::show_export_outcome(result);
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_export_xlsx_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            let result = desk_ref.report.export_current(ExportFormat::ExcelTsv, None);
            desk_writes::show_export_outcome(result);
            sync_report_to_ui(&app, &desk_ref);
        }
    });
    app.on_report_cell_link_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |dt, name| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            dispatch_navigation_target(
                &app,
                &mut state_ref,
                &mut desk_ref,
                WorkspaceNavigationTarget::DocumentForm {
                    doctype: dt.to_string(),
                    name: name.to_string(),
                },
            );
        }
    });
    app.on_report_switch_view_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            navigate_frappe_browser(&app, &mut state_ref, &mut desk_ref);
        }
    });
    app.on_report_print_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let report_name = desk_ref.report.state().report_name.clone();
            navigate_view_route(&app, &mut state_ref, &mut desk_ref,
                Route::Print { doctype: "Report".into(), name: report_name, format: String::new() });
        }
    });

    // --- Shard 3: Write Path Dialogs & Collaboration ---
    app.on_link_popup_query_edited({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |query| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let field_key = desk_ref.write.state.link_popup.field_key.clone();
                let field_label = desk_ref.write.state.link_popup.field_label.clone();
                let target_dt = desk_ref.write.state.link_popup.target_doctype.clone();
                let _ = desk_ref.write.trigger_link_search(
                    &client,
                    &field_key,
                    &field_label,
                    &target_dt,
                    query.as_str(),
                    None,
                );
                sync_write_dialogs_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_link_popup_option_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |value| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if let Some((key, chosen)) = desk_ref.write.select_link_option(value.as_str()) {
                if desk_ref.write.state.quick_entry.open {
                    desk_ref.write.edit_quick_entry_field(&key, &chosen);
                } else {
                    let mut state_ref = state.borrow_mut();
                    if let Some(document) = state_ref.frappe_current_document_payload.as_mut() {
                        if let Some(object) = document.as_object_mut() {
                            object.insert(key, serde_json::Value::String(chosen));
                            state_ref.frappe_form_dirty = true;
                            let document_name = state_ref.frappe_current_document.clone();
                            refresh_frappe_form(&app, &mut state_ref, &document_name);
                        }
                    }
                }
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_link_popup_dismissed({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.write.dismiss_link_popup();
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_quick_entry_field_edited({
        let app = app.as_weak();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.write.state.quick_entry.busy {
                return;
            }
            desk_ref.write.edit_quick_entry_field(key.as_str(), val.as_str());
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_quick_entry_link_search_requested({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, target_dt| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.write.trigger_link_search(
                    &client,
                    key.as_str(),
                    key.as_str(),
                    target_dt.as_str(),
                    "",
                    None,
                );
                sync_write_dialogs_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_quick_entry_save_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        move || desk_writes::start_quick_entry(&app.unwrap(), &mut desk.borrow_mut())
    });
    app.on_quick_entry_edit_full_form_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(draft) = desk_ref.write.promote_quick_entry_to_full_form() {
                state_ref.frappe_current_document_payload = Some(draft);
                state_ref.frappe_form_dirty = true;
                sync_write_dialogs_to_ui(&app, &desk_ref);
                let doctype = active_frappe_doctype(&state_ref).to_owned();
                refresh_frappe_form(&app, &mut state_ref, "");
                navigate_route(
                    &app,
                    &mut state_ref,
                    &mut desk_ref,
                    Route::NewForm { doctype },
                );
            }
        }
    });
    app.on_quick_entry_cancelled({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.write.state.quick_entry.busy {
                return;
            }
            desk_ref.write.state.quick_entry.close();
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_closed({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.write.state.child_row_modal.close();
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref.write.edit_child_row_field(doc, key.as_str(), val.as_str());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_add_row_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype).cloned();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref.write.add_child_row_in_modal(doc, meta.as_ref());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_duplicate_row_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype).cloned();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref
                    .write
                    .duplicate_child_row_in_modal(doc, meta.as_ref());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_delete_row_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype).cloned();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref.write.delete_child_row_in_modal(doc, meta.as_ref());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_move_row_up({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype).cloned();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref
                    .write
                    .move_child_row_in_modal(doc, -1, meta.as_ref());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_move_row_down({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype).cloned();
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref
                    .write
                    .move_child_row_in_modal(doc, 1, meta.as_ref());
                state_ref.frappe_form_dirty = true;
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_navigate_row({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |delta| {
            let app = app.unwrap();
            let state_ref = state.borrow();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let meta = state_ref.frappe_metadata.get(&doctype);
            if let Some(doc) = state_ref.frappe_current_document_payload.as_ref() {
                let current = desk_ref.write.state.child_row_modal.row_index as i32;
                let total = desk_ref.write.state.child_row_modal.total_rows as i32;
                if total > 0 {
                    let target = (current + delta).clamp(0, total - 1) as usize;
                    desk_ref.write.navigate_child_row_in_modal(doc, target, meta);
                }
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_confirm_dialog_cancelled({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.write.state.confirm_dialog.busy {
                return;
            }
            desk_ref.write.state.confirm_dialog.close();
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_confirm_dialog_confirmed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |kind_str| {
            let app = app.unwrap();
            let state = state.borrow();
            let mut desk = desk.borrow_mut();
            let Some(kind) = ConfirmActionKind::from_action_str(kind_str.as_str()) else {
                return;
            };
            if app.get_frappe_form_busy()
                || !desk.write.state.confirm_dialog.open
                || desk.write.state.confirm_dialog.kind != Some(kind)
            {
                return;
            }
            let action = match kind {
                ConfirmActionKind::Delete => "Delete",
                ConfirmActionKind::Cancel => "Cancel",
                ConfirmActionKind::Amend => "Amend",
            };
            let Some((client, doctype, _)) = saved_form_session(&app, &state, action) else {
                desk.write.state.confirm_dialog.close();
                sync_write_dialogs_to_ui(&app, &desk);
                return;
            };
            let current_doc = state.frappe_current_document_payload.clone();
            let mut write = desk.write.clone();
            write.state.confirm_dialog.kind = Some(kind);
            desk.write.state.confirm_dialog.busy = true;
            sync_write_dialogs_to_ui(&app, &desk);
            spawn_form_operation(
                &app,
                &desk,
                move || write.execute_confirmed_action(&client, current_doc.as_ref()),
                move |app, state, desk, result| {
                    desk.write.state.confirm_dialog.close();
                    sync_write_dialogs_to_ui(app, desk);
                    match result {
                        Ok(ConfirmedActionOutcome::Deleted { .. }) => {
                            navigate_frappe_browser(app, state, desk);
                            show_alert("Deleted", "green");
                        }
                        Ok(ConfirmedActionOutcome::Cancelled { name, .. }) => {
                            state.frappe_form_dirty = false;
                            refresh_frappe_form(app, state, &name);
                            app.set_frappe_banner_text("Cancelled".into());
                            show_alert("Cancelled", "green");
                        }
                        Ok(ConfirmedActionOutcome::Amended { doc }) => {
                            state.frappe_current_document_payload = Some(doc);
                            state.frappe_current_document.clear();
                            state.frappe_form_dirty = true;
                            navigate_route(app, state, desk, Route::NewForm { doctype });
                            refresh_frappe_form(app, state, "");
                        }
                        Err(error) => {
                            show_frappe_form_error(app, action, &error);
                            show_alert(error, "red");
                        }
                    }
                },
            );
        }
    });
    app.on_comment_panel_add_comment({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |text| submit_frappe_form_comment(&app.unwrap(), &state.borrow(), &desk.borrow(), text, true)
    });
    app.on_comment_panel_add_assignment({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |user, desc| change_frappe_assignment(&app.unwrap(), &state.borrow(), &desk.borrow(), user, Some(desc))
    });
    app.on_comment_panel_remove_assignment({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |user| change_frappe_assignment(&app.unwrap(), &state.borrow(), &desk.borrow(), user, None)
    });
    app.on_comment_panel_attach_file({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |path, is_private| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let docname = state_ref.frappe_current_document.clone();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.write.attach_local_file(
                    &client,
                    &doctype,
                    &docname,
                    std::path::Path::new(path.as_str()),
                    is_private,
                );
                sync_write_dialogs_to_ui(&app, &desk_ref);
            }
        }
    });
    app.on_comment_panel_refresh_attachments({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let docname = state_ref.frappe_current_document.clone();
            if let Some(client) = active_client(&mut state_ref, &desk_ref) {
                let _ = desk_ref.write.refresh_attachments(&client, &doctype, &docname);
                sync_write_dialogs_to_ui(&app, &desk_ref);
            }
        }
    });

    // --- Shard 4: View Switcher, Dashboard, Kanban, Calendar, Print Preview ---
    app.on_frappe_view_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |view_str| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let mode = FrappeViewMode::from_str(view_str.as_str());
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            match mode {
                FrappeViewMode::List => {
                    desk_ref.views.active_view = FrappeViewMode::List;
                    desk_ref.views.active_doctype = doctype;
                    sync_views_to_ui(&app, &desk_ref);
                    navigate_frappe_browser(&app, &mut state_ref, &mut desk_ref);
                }
                FrappeViewMode::Report => {
                    let route = Route::ListReport { doctype };
                    navigate_route(&app, &mut state_ref, &mut desk_ref, route.clone());
                    restore_route_context(&app, &mut state_ref, &mut desk_ref, &route);
                }
                FrappeViewMode::Dashboard => navigate_view_route(&app, &mut state_ref, &mut desk_ref, Route::Dashboard { doctype }),
                FrappeViewMode::Kanban => navigate_view_route(&app, &mut state_ref, &mut desk_ref, Route::Kanban { doctype, board: String::new() }),
                FrappeViewMode::Calendar => navigate_view_route(&app, &mut state_ref, &mut desk_ref, Route::Calendar { doctype }),
                FrappeViewMode::PrintPreview => {
                    let name = state_ref.frappe_current_document.clone();
                    navigate_view_route(&app, &mut state_ref, &mut desk_ref, Route::Print { doctype, name, format: String::new() });
                }
            }
        }
    });
    app.on_frappe_open_print_preview({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            let docname = state_ref.frappe_current_document.clone();
            navigate_view_route(&app, &mut state_ref, &mut desk_ref,
                Route::Print { doctype, name: docname, format: String::new() });
        }
    });
    app.on_dashboard_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let route = desk_ref.router.current().clone();
            load_view_route(&app, &mut state_ref, &mut desk_ref, &route);
        }
    });
    app.on_dashboard_card_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            let Some(card) = desk.views.dashboard.number_cards.iter().find(|card| card.id == name.as_str()) else { return };
            let doctype = card.name.clone();
            if doctype.is_empty() { return; }
            let filters = parse_route_filters(&doctype, &card.filters.to_string()).unwrap_or_default();
            open_filtered_list(&app, &mut state, &mut desk, &doctype, filters);
        }
    });
    app.on_dashboard_chart_option_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |chart, is_timespan, value| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let selection = desk.views.dashboard.chart_choices.entry(chart.to_string()).or_default();
            if is_timespan {
                selection.timespan = value.to_string();
                if value == crate::frappe_views::dashboard::CUSTOM_DATE_RANGE {
                    if let Some(card) = desk.views.dashboard.chart_cards.iter_mut()
                        .find(|card| card.document_name == chart.as_str())
                    {
                        card.timespan = value.to_string();
                    }
                    sync_views_to_ui(&app, &desk);
                    return;
                }
                selection.date_range = None;
            } else {
                selection.interval = value.to_string();
            }
            let route = desk.router.current().clone();
            load_view_route(&app, &mut state.borrow_mut(), &mut desk, &route);
        }
    });
    app.on_dashboard_chart_range_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |chart, start, end| {
            let app = app.unwrap();
            let parse = |raw: &str| chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
            let Some((start, end)) = parse(start.as_str()).zip(parse(end.as_str())) else { return };
            if start > end { return; }
            let mut desk = desk.borrow_mut();
            let selection = desk.views.dashboard.chart_choices.entry(chart.to_string()).or_default();
            selection.timespan = crate::frappe_views::dashboard::CUSTOM_DATE_RANGE.into();
            selection.date_range = Some((start.to_string(), end.to_string()));
            let route = desk.router.current().clone();
            load_view_route(&app, &mut state.borrow_mut(), &mut desk, &route);
        }
    });
    app.on_kanban_filter_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, value| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if key.is_empty() {
                desk.views.kanban.standard_filters.clear();
            } else if value.trim().is_empty() {
                desk.views.kanban.standard_filters.remove(key.as_str());
            } else {
                desk.views.kanban.standard_filters.insert(key.to_string(), value.trim().to_owned());
            }
            let route = desk.router.current().clone();
            load_view_route(&app, &mut state.borrow_mut(), &mut desk, &route);
        }
    });
    app.on_kanban_add_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |column| {
            let mut desk = desk.borrow_mut();
            let fields = desk.views.kanban.active_board()
                .filter(|_| !column.is_empty())
                .map(|board| (board.field_name.clone(), serde_json::json!(column.as_str())));
            open_new_view_form(&app.unwrap(), &mut state.borrow_mut(), &mut desk, fields);
        }
    });
    app.on_calendar_date_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |date, first_hour, end_hour| {
            let mut desk = desk.borrow_mut();
            let map = &desk.views.calendar.config.field_map;
            let mut fields = serde_json::Map::new();
            if let Ok(day) = chrono::NaiveDate::parse_from_str(date.as_str(), "%Y-%m-%d") {
                if first_hour < 0 {
                    fields.insert(map.start.clone(), serde_json::json!(date.as_str()));
                    fields.insert(map.end.clone(), serde_json::json!(date.as_str()));
                    if let Some(all_day) = &map.all_day {
                        fields.insert(all_day.clone(), serde_json::json!(1));
                    }
                } else {
                    let start = day.and_hms_opt(0, 0, 0).unwrap() + chrono::Duration::hours(i64::from(first_hour));
                    let end = day.and_hms_opt(0, 0, 0).unwrap() + chrono::Duration::hours(i64::from(end_hour));
                    let time_value = |time: chrono::NaiveDateTime| serde_json::json!(time.format("%Y-%m-%d %H:%M:%S").to_string());
                    fields.insert(map.start.clone(), time_value(start));
                    if map.end != map.start {
                        fields.insert(map.end.clone(), time_value(end));
                    }
                }
            }
            if date.is_empty() || !fields.is_empty() {
                open_new_view_form(&app.unwrap(), &mut state.borrow_mut(), &mut desk, fields);
            }
        }
    });
    app.on_kanban_board_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |board| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            let doctype = desk.views.active_doctype.clone();
            navigate_view_route(&app, &mut state.borrow_mut(), &mut desk,
                Route::Kanban { doctype, board: board.to_string() });
        }
    });
    app.on_kanban_card_opened({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let dt = desk_ref.views.active_doctype.clone();
            dispatch_navigation_target(
                &app,
                &mut state_ref,
                &mut desk_ref,
                WorkspaceNavigationTarget::DocumentForm {
                    doctype: dt,
                    name: name.to_string(),
                },
            );
        }
    });
    app.on_kanban_card_moved({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name, from_col, to_col| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.views.kanban.loading {
                return;
            }
            queue_view_work(&app, &mut state_ref, &mut desk_ref, move |views, client| {
                let _ = views.move_kanban_card(Some(client), name.as_str(), from_col.as_str(), to_col.as_str());
            });
        }
    });
    app.on_kanban_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let route = desk_ref.router.current().clone();
            load_view_route(&app, &mut state_ref, &mut desk_ref, &route);
        }
    });
    app.on_calendar_prev_period({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.calendar.prev_period();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_next_period({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.calendar.next_period();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_today_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.calendar.go_today();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_mode_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |mode_str| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let mode = CalendarMode::from_str(mode_str.as_str());
            desk_ref.views.calendar.set_mode(mode);
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_event_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let dt = desk_ref.views.active_doctype.clone();
            dispatch_navigation_target(
                &app,
                &mut state_ref,
                &mut desk_ref,
                WorkspaceNavigationTarget::DocumentForm {
                    doctype: dt,
                    name: name.to_string(),
                },
            );
        }
    });
    app.on_calendar_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_print_preview_close_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if !navigate_router_history(&app, &mut state_ref, &mut desk_ref, false) {
                let doctype = active_frappe_doctype(&state_ref).to_owned();
                let name = state_ref.frappe_current_document.clone();
                navigate_route(
                    &app,
                    &mut state_ref,
                    &mut desk_ref,
                    Route::Form { doctype, name },
                );
            }
        }
    });
    app.on_print_format_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |fmt| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.print_preview.active_print_format = fmt.to_string();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.print_preview.refresh_preview(client);
            });
        }
    });
    app.on_print_letterhead_toggled({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |include| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.print_preview.include_letterhead = include;
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.print_preview.refresh_preview(client);
            });
        }
    });
    app.on_print_letterhead_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |lh| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.views.print_preview.active_letterhead = lh.to_string();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.print_preview.refresh_preview(client);
            });
        }
    });
    app.on_print_save_pdf_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || desk_writes::start_print(&app.unwrap(), &mut state.borrow_mut(), &desk.borrow(), true)
    });
    app.on_print_to_printer_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || desk_writes::start_print(&app.unwrap(), &mut state.borrow_mut(), &desk.borrow(), false)
    });
    app.on_print_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            queue_view_work(&app, &mut state_ref, &mut desk_ref, |views, client| {
                let _ = views.print_preview.refresh_preview(client);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_workspace_precedes_last_workspace() {
        let mut boot = serde_json::json!({
            "user": {
                "default_workspace": {"name": "Selling"},
                "last_workspace": "Stock"
            }
        });
        assert_eq!(landing_workspace(Some(&boot), &[]), "Selling");
        boot["user"]["default_workspace"] = serde_json::Value::Null;
        assert_eq!(landing_workspace(Some(&boot), &[]), "Stock");
    }

    #[test]
    fn workspace_filters_preserve_operators_values_and_repeated_fields() {
        let filters = parse_route_filters(
            "Sales Invoice",
            r#"[["docstatus","=",1],["Sales Invoice","posting_date",">=","2026-01-01"],["posting_date","<","2027-01-01"]]"#,
        );
        assert_eq!(
            filters,
            Some(vec![
                serde_json::json!(["Sales Invoice", "docstatus", "=", 1]),
                serde_json::json!(["Sales Invoice", "posting_date", ">=", "2026-01-01"]),
                serde_json::json!(["Sales Invoice", "posting_date", "<", "2027-01-01"]),
            ]),
        );
        assert_eq!(parse_route_filters("Sales Invoice", "[[1,2,3]]"), None);
    }

    #[test]
    fn context_doctype_defaults_are_screen_specific() {
        assert_eq!(choose_context_doctype(5, "", None), "Sales Invoice");
        assert_eq!(choose_context_doctype(6, "", None), "Sales Invoice");
        assert_eq!(choose_context_doctype(7, "", None), "Account");
        assert_eq!(choose_context_doctype(11, "", None), "Sales Invoice");
        assert_eq!(choose_context_doctype(12, "", None), "Task");
        assert_eq!(choose_context_doctype(13, "", None), "Sales Invoice");
        assert_eq!(choose_context_doctype(14, "", None), "Sales Invoice");
    }

    #[test]
    fn context_doctype_preserves_existing_context_and_prefers_override() {
        assert_eq!(choose_context_doctype(7, "Item", None), "Item");
        assert_eq!(
            choose_context_doctype(7, "Item", Some("Sales Invoice")),
            "Sales Invoice"
        );
    }

    #[test]
    fn report_key_normalization_accepts_tab_prefixed_keys() {
        assert_eq!(normalized_report_key("`tabSales Invoice`.`name`"), "name");
        assert_eq!(normalized_report_key("name"), "name");
    }

    #[test]
    fn report_route_name_replaces_placeholder_but_preserves_selected_report() {
        assert_eq!(
            report_route_name_with_default("Report", "General Ledger"),
            "General Ledger"
        );
        assert_eq!(
            report_route_name_with_default("", "General Ledger"),
            "General Ledger"
        );
        assert_eq!(
            report_route_name_with_default("Stock Balance", "General Ledger"),
            "Stock Balance"
        );
    }

    #[test]
    fn report_startup_distinguishes_doctype_view_from_named_report() {
        assert_eq!(
            startup_report_route(Some("frappe-report"), Some("Item".into()), None),
            Route::ListReport { doctype: "Item".into() }
        );
        assert_eq!(
            startup_report_route(Some("frappe-report"), Some("Item".into()), Some("Stock Balance".into())),
            Route::Report { name: "Stock Balance".into() }
        );
        assert_eq!(
            startup_report_route(Some("report"), Some("Item".into()), None),
            Route::Report { name: "General Ledger".into() }
        );
    }

    #[test]
    fn report_builder_fields_follow_doctype_defaults() {
        let meta = serde_json::json!({
            "title_field": "item_name",
            "image_field": "image",
            "fields": [
                {"fieldname": "item_name", "fieldtype": "Data", "in_list_view": 1},
                {"fieldname": "item_group", "fieldtype": "Link", "in_standard_filter": 1},
                {"fieldname": "secret", "fieldtype": "Data", "in_list_view": 1, "report_hide": 1},
                {"fieldname": "children", "fieldtype": "Table", "in_list_view": 1},
                {"fieldname": "computed", "fieldtype": "Data", "in_list_view": 1, "is_virtual": 1}
            ]
        });
        assert_eq!(
            report_builder_fields(&meta),
            ["name", "docstatus", "item_name", "image", "item_group"]
        );
    }

    #[test]
    fn report_route_restore_opens_when_same_named_report_never_loaded() {
        assert!(should_open_report_route(
            "General Ledger",
            false,
            "General Ledger"
        ));
        assert!(!should_open_report_route(
            "General Ledger",
            true,
            "General Ledger"
        ));
        assert!(should_open_report_route(
            "Report",
            false,
            "General Ledger"
        ));
        assert!(!should_open_report_route("Report", false, ""));
    }
}
