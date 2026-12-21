// Khitmee Desktop native Frappe rendering engine.

mod attachments;
mod desk_print;
mod journal_voucher;
mod desk_services;
pub(super) mod page_head;
mod sidebar;
pub(crate) mod desk_writes;
pub(super) mod item_variants;
pub(super) mod party_configuration;
mod item_transactions;
pub(super) mod party_items;
pub(super) mod party_overview;
mod link_queries;
pub(crate) mod material_request;
#[cfg(test)]
mod material_request_tests;
pub(super) mod item_opening;
#[cfg(test)]
mod boot_cache_tests;
#[cfg(test)]
mod item_opening_tests;
pub(super) mod item_prices;
#[cfg(test)]
mod item_price_tests;
pub(super) mod stock_entry;
pub(super) mod stock_entry_actions;
pub(crate) mod stock_production;
pub(super) mod stock_manufacturing;
pub(crate) mod stock_selector;
mod master_fields;
#[cfg(test)]
mod master_link_tests;
pub(super) mod item_stock;
#[cfg(test)]
mod item_stock_tests;
pub(super) mod journal_entry;
pub(super) mod journal_actions;
pub(crate) mod exchange_rate_revaluation;
pub(crate) mod stock_warehouses;
mod source_picker;
pub(super) mod payment_outstanding;
pub(crate) mod payment_reconciliation;
pub(super) mod party_cards;
pub(super) mod party_groups;
#[cfg(test)]
mod master_group_tests;
pub(super) mod unreconcile;
pub(super) mod accounting_dimensions;
pub(super) mod update_items;
pub(super) mod procurement;
#[cfg(test)]
mod procurement_tests;

use crate::frappe_core::{
    active_frappe_doctype, live_erp_client, refresh_frappe_form,
    slint_model, PilotState,
};
use crate::frappe_report::export::ExportFormat;
use crate::frappe_report::ReportController;
use crate::frappe_views::{
    CalendarMode, FrappeViewMode, FrappeViewsController,
};
use crate::frappe_workspace::controller::WorkspaceWidget;
use crate::frappe_workspace::{
    WorkspaceChartCardViewModel, WorkspaceController, WorkspaceNavigationTarget,
    WorkspaceNumberCardViewModel, WorkspaceShortcutViewModel,
};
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
use khitmee_erp::workspace::{parse_workspace_sidebar_items, SessionInfo, WorkspacePage, WorkspaceShortcut, WorkspaceSidebarItem};
use khitmee_erp::{friendly_message, is_session_expired_error, ErpClient};
use slint::{ComponentHandle, Model, SharedString};
use std::collections::HashSet;
use std::cell::{Cell, RefCell};
use std::env;
use std::rc::Rc;

thread_local! {
    static WORKSPACE_ASYNC_CONTEXT: RefCell<
        Option<(Rc<RefCell<PilotState>>, Rc<RefCell<FullDeskControllers>>)>,
    > = RefCell::new(None);
}

#[derive(Default)]
pub(crate) struct DeskLoads {
    pub(super) list: RouteGeneration,
    pub(super) group_by: RouteGeneration,
    pub(super) group_editor: RouteGeneration,
    pub(super) list_pages: std::collections::VecDeque<super::list::CachedListPage>,
    pub(super) list_grid: Option<super::list::ListGrid>,
    pub(super) list_window: Option<(usize, usize)>,
    pub(super) list_scroll_to_restore: Option<i32>,
    pub(super) rendered_list: Option<super::list::ListRequest>,
    pub(super) form_loaded: Option<(String, String, std::time::Instant)>,
    pub(super) report_columns: std::collections::VecDeque<(Route, Vec<crate::frappe_report::GridColumnDto>)>,
    pub(super) form: RouteGeneration,
    party_overview: [RouteGeneration; 3],
    party_overview_open: RouteGeneration,
    pub(super) tree_search: RouteGeneration,
    pub(super) tree_search_requested: bool,
    pub(super) write_revision: u64,
    pub(super) form_feedback: Option<String>,
    reconciliation_refresh: RouteGeneration,
    reconciliation_dimensions: Option<(serde_json::Value, serde_json::Value)>,
    pub(super) form_rendered_tab: Option<usize>,
    pub(super) form_enriched: bool,
    pub(super) hide_empty_read_only_fields: Option<bool>,
    pub(super) form_extras: Option<super::form::FormExtras>,
    report: RouteGeneration,
    report_settings: std::sync::Arc<std::sync::Mutex<()>>,
    report_filter_search: RouteGeneration,
    view: RouteGeneration,
}

impl DeskLoads {
    pub(super) fn invalidate_write(&mut self) {
        self.write_revision = self.write_revision.wrapping_add(1);
        self.list_pages.clear();
        self.report_columns.clear();
        self.form_loaded = None;
    }

    fn invalidate(&mut self) {
        self.form_feedback = None;
        self.list_scroll_to_restore = None;
        self.list.bump();
        self.group_by.bump();
        self.group_editor.bump();
        self.form.bump();
        self.reconciliation_refresh.bump();
        self.reconciliation_dimensions = None;
        self.report.bump();
        self.report_filter_search.bump();
        self.view.bump();
    }
}

pub(super) fn with_desk_state(apply: impl FnOnce(&mut PilotState, &mut FullDeskControllers)) {
    let context = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone());
    if let Some((state, desk)) = context {
        apply(&mut state.borrow_mut(), &mut desk.borrow_mut());
    }
}

pub(super) fn spawn_desk_load<T: Send + 'static>(
    app: &AppWindow,
    generation: &RouteGeneration,
    job: impl FnOnce() -> T + Send + 'static,
    apply: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) {
    spawn_desk_job(app, generation, true, job, apply);
}

pub(super) fn spawn_desk_background<T: Send + 'static>(
    app: &AppWindow,
    generation: &RouteGeneration,
    job: impl FnOnce() -> T + Send + 'static,
    apply: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) {
    spawn_desk_job(app, generation, false, job, apply);
}

fn spawn_desk_job<T: Send + 'static>(
    app: &AppWindow,
    generation: &RouteGeneration,
    foreground: bool,
    job: impl FnOnce() -> T + Send + 'static,
    apply: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) {
    let generation = generation.clone();
    let token = generation.bump();
    let queued_generation = generation.clone();
    let job = move || queued_generation.is_current(token).then(job);
    let complete = move |app: AppWindow, result| {
        if !generation.is_current(token) {
            return;
        }
        if let Some(result) = result {
            with_desk_state(|state, desk| apply(&app, state, desk, result));
        }
    };
    if foreground {
        spawn_erp(app.as_weak(), job, complete);
    } else {
        crate::runtime::spawn_erp_background(app.as_weak(), job, complete);
    }
}

pub(in crate::frappe_core) fn before_save_validation_error(doc: &serde_json::Value) -> Option<String> {
    journal_entry::payment_reference_error(doc)
        .or_else(|| exchange_rate_revaluation::rounding_loss_error(doc))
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

enum WorkspaceAsyncMessage {
    Login {
        generation: u64,
        username: String,
        remember_server: bool,
        result: Result<AuthenticatedSession, String>,
    },
    Sidebar {
        generation: u64,
        result: Result<(Vec<WorkspaceSidebarItem>, Option<serde_json::Value>, crate::SysDefaults, sidebar::SidebarAssets), WorkspaceAsyncError>,
    },
    WorkspacePage {
        generation: u64,
        result: Result<WorkspacePage, WorkspaceAsyncError>,
    },
    CachedHome {
        generation: u64,
        page: WorkspacePage,
    },
    WorkspaceLayout {
        generation: u64,
        page: WorkspacePage,
    },
    WorkspaceWidget {
        generation: u64,
        widget: WorkspaceWidget,
    },
}

pub(crate) struct AuthenticatedSession {
    client: ErpClient,
    session: SessionInfo,
    boot: Option<serde_json::Value>,
    cached_boot: bool,
}

impl AuthenticatedSession {
    pub(crate) fn load(client: ErpClient, session: SessionInfo, defer_defaults: bool) -> Self {
        Self::load_with_cache(client, session, defer_defaults, super::route_cache::boot_path)
    }

    fn load_with_cache(
        client: ErpClient,
        session: SessionInfo,
        defer_defaults: bool,
        boot_path: impl Fn(&ErpClient) -> Option<std::path::PathBuf>,
    ) -> Self {
        let cached = super::route_cache::cached_boot(&client, boot_path(&client));
        let cached_boot = cached.is_some();
        let boot = cached.or_else(|| super::route_cache::fetch_boot(&client, boot_path(&client)));
        if !defer_defaults {
            client.system_defaults();
        }
        Self { client, session, boot, cached_boot }
    }
}

fn without_form_overlay(boot: &serde_json::Value) -> serde_json::Value {
    let mut boot = boot.clone();
    if let Some(sysdefaults) = boot.get_mut("sysdefaults").and_then(serde_json::Value::as_object_mut) {
        sysdefaults.remove("round_row_wise_tax");
    }
    boot
}

fn boot_matches_ignoring_form_overlay(current: &serde_json::Value, stale: &serde_json::Value) -> bool {
    current == stale || without_form_overlay(current) == without_form_overlay(stale)
}

fn carry_form_overlay(current: &serde_json::Value, mut fresh: serde_json::Value) -> serde_json::Value {
    let Some(overlay) = current.get("sysdefaults").and_then(|sysdefaults| sysdefaults.get("round_row_wise_tax")).cloned() else {
        return fresh;
    };
    if let Some(sysdefaults) = fresh.get_mut("sysdefaults").and_then(serde_json::Value::as_object_mut) {
        sysdefaults.entry("round_row_wise_tax").or_insert(overlay);
    }
    fresh
}

fn revalidate_boot(app: &AppWindow, client: ErpClient, stale: serde_json::Value) {
    crate::runtime::spawn_erp_background(app.as_weak(), move || {
        let fresh = super::route_cache::fetch_boot(&client, super::route_cache::boot_path(&client));
        (client, fresh)
    }, move |app, (client, fresh)| {
        let Some(fresh) = fresh.filter(|fresh| *fresh != stale) else { return };
        let Some((state, desk)) = WORKSPACE_ASYNC_CONTEXT.with(|slot| slot.borrow().clone()) else { return };
        {
            let mut state = state.borrow_mut();
            let same_session = state.erp_client.as_ref().is_some_and(|current| {
                current.base_url() == client.base_url() && current.username() == client.username()
            });
            let Some(current) = state.frappe_boot.as_ref() else { return };
            if !same_session || !boot_matches_ignoring_form_overlay(current, &stale) {
                return;
            }
            let fresh = carry_form_overlay(current, fresh);
            state.frappe_boot = Some(fresh);
        }
        let _ = start_sidebar_async(&app, &desk);
    });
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
        | Route::ListReport { doctype, .. }
        | Route::Print { doctype, .. } => Some(doctype.as_str()),
        Route::Home { .. }
        | Route::Report { .. }
        | Route::NamedDashboard { .. }
        | Route::Page { .. }
        | Route::Counter(_)
        | Route::Login => None,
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
            return Route::list_report(doctype);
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
        11 => {
            if desk.views.dashboard.named_dashboard && !desk.views.dashboard.dashboard_name.is_empty()
            {
                Route::NamedDashboard {
                    name: desk.views.dashboard.dashboard_name.clone(),
                }
            } else {
                Route::Dashboard {
                    doctype: active_doctype(),
                }
            }
        }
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
        Route::ListReport { doctype, options } => Route::ListReport {
            doctype: contextual_route_doctype(5, &doctype, state),
            options,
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
        Route::NamedDashboard { name } => Route::NamedDashboard {
            name: name.trim().to_owned(),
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
    let path = route.desk_path().unwrap_or_default();
    crate::runtime::perf_trace::start(&path);
    if !matches!(route, Route::Print { .. }) {
        app.set_print_page_image(slint::Image::default());
    }
    app.set_frappe_group_editor_open(false);
    app.set_frappe_group_editor_saving(false);
    app.set_current_screen(route.screen_id());
    if app.get_shell_visible() {
        crate::runtime::perf_trace::shell_ready();
    }
    app.set_shell_desk_path(path.into());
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
            .and_then(|metadata| super::boot::frappe_root_meta_ref(metadata, &doctype))
            .and_then(|metadata| metadata.get("module")?.as_str())
            .unwrap_or_default();
        let shell = crate::frappe_core::boot::frappe_shell_for_doctype(boot, &doctype, module);
        state.frappe_active_workspace =
            crate::frappe_core::boot::frappe_workspace_for_doctype(boot, &shell, &doctype);
        desk.active_doctype = doctype.clone();
        desk.views.active_doctype = doctype;
    }
    if !matches!(route, Route::Print { .. }) {
        desk.views.print_preview.discard_pdf();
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
    let shell = desk.next_sidebar_shell.take().unwrap_or_else(|| {
        if desk.router.current() == &route {
            desk.router.current_shell().map(str::to_owned)
        } else if !matches!(route, Route::Home { .. } | Route::Counter(_) | Route::Login) {
            desk.sidebar.current_shell(desk).map(str::to_owned)
        } else {
            None
        }
    });
    if matches!(route, Route::NewForm { .. }) {
        if let Some(extras) = state.desk_loads.form_extras.as_mut() { extras.dimensions = None; }
    }
    let changed = desk.router.current() != &route || desk.router.current_shell() != shell.as_deref();
    if changed || matches!(route, Route::Form { .. } | Route::NewForm { .. }) {
        reset_form_view(app, state, desk);
    }
    if changed {
        crate::runtime::perf_trace::start(&route.desk_path().unwrap_or_default());
        app.set_shell_busy(false);
        state.desk_loads.invalidate();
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
        let current = desk.router.navigate_in_shell(route, shell).clone();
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
        desk.reveal_active_sidebar_section();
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

pub(super) fn open_single_form(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doctype: String,
) {
    let route = Route::Form { name: doctype.clone(), doctype };
    desk.router.replace_current(route.clone());
    reset_form_view(app, state, desk);
    state.frappe_form_dirty = false;
    state.frappe_active_tab = 0;
    apply_route_context(state, desk, &route);
    apply_router_route(app, &route, desk.router.can_go_back(), desk.router.can_go_forward());
    sync_route_sidebar(app, desk);
    restore_route_context(app, state, desk, &route);
}

pub(crate) fn navigate_frappe_browser(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
) {
    let doctype = active_frappe_doctype(state).to_owned();
    let is_tree = state.frappe_metadata.get(&doctype)
        .and_then(|metadata| {
            frappe_root_meta(metadata, &doctype)
                .map(|meta| frappe_core::tree::frappe_meta_is_tree_view(metadata, &meta))
        })
        .unwrap_or(false);
    let route = if is_tree { Route::Tree { doctype } } else { Route::List { doctype } };
    if desk.router.current() != &route {
        let list_to_restore = match (&route, desk.router.current(), desk.router.previous_view()) {
            (Route::List { doctype }, Route::Form { .. } | Route::NewForm { .. }, Some(RouteViewState::List(view)))
                if desk.router.previous() == Some(&route) => Some((doctype.clone(), view.clone())),
            _ => None,
        };
        navigate_route(app, state, desk, route);
        if let Some((doctype, view)) = list_to_restore {
            restore_list_view(state, desk, &doctype, view);
        } else {
            state.frappe_filter.clear();
            state.frappe_filters.clear();
            state.frappe_limit = state.frappe_page_size;
        }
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
    match route {
        Route::Home { workspace } => {
            let workspace = if workspace.is_empty() {
                landing_workspace(state.frappe_boot.as_ref(), &desk.workspace.workspace.sidebar_items)
            } else {
                workspace.clone()
            };
            if !workspace.is_empty() {
                let _ = start_workspace_page(app, desk, &workspace);
            }
        }
        Route::List { .. } | Route::Tree { .. } => {
            super::tree::reset_frappe_tree_search(app, state);
            refresh_frappe_list(app, state);
        }
        Route::ListReport { doctype, .. } => {
            desk.views.active_view = FrappeViewMode::Report;
            app.set_frappe_active_view(FrappeViewMode::Report.as_str().into());
            open_report_async(app, state, desk, doctype, ReportEntry::Builder, Default::default());
        }
        Route::Form { doctype, name } => {
            if super::form::form_is_fresh(state, doctype, name) {
                super::form::complete_cached_form(app, state, doctype, name);
            } else {
                refresh_frappe_form(app, state, name);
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
                open_report_async(app, state, desk, name, ReportEntry::Query, Default::default());
            } else {
                sync_report_to_ui(app, desk);
            }
        }
        Route::Dashboard { .. }
        | Route::NamedDashboard { .. }
        | Route::Kanban { .. }
        | Route::Calendar { .. }
        | Route::Print { .. } => {
            load_view_route(app, state, desk, route);
        }
        Route::Counter(_) | Route::Page { .. } | Route::Login => {}
    }
}

pub(crate) fn navigate_and_load(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    route: Route,
) {
    navigate_route(app, state, desk, route);
    let current = desk.router.current().clone();
    restore_route_context(app, state, desk, &current);
}

struct ReportSettingsLoad {
    generation: RouteGeneration,
    token: u64,
    lock: std::sync::Arc<std::sync::Mutex<()>>,
}

impl ReportSettingsLoad {
    fn next(loads: &DeskLoads) -> Self {
        Self {
            generation: loads.report.clone(),
            token: loads.report.current().wrapping_add(1),
            lock: loads.report_settings.clone(),
        }
    }

    fn run(&self, report: &mut ReportController, client: &ErpClient, ignore_prepared: bool) {
        if report.run_active_report(client, ignore_prepared).is_ok() && report.builder_group_is_dirty() {
            let _locked = self.lock.lock().expect("Report settings lock");
            if self.generation.is_current(self.token) {
                report.save_builder_group(client);
            }
        }
    }
}

enum ReportEntry {
    Builder,
    Query,
    WorkspaceChart,
}

fn open_report_async(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
    name: &str,
    entry: ReportEntry,
    mut filters: serde_json::Map<String, serde_json::Value>,
) {
    let builder = matches!(entry, ReportEntry::Builder);
    app.set_chart_dialog_open(false);
    app.set_report_dashboard_dialog("".into());
    app.set_report_can_set_chart(frappe_boot_user_can(state.frappe_boot.as_ref(), "can_create", "Dashboard Chart"));
    app.set_report_can_create_card(frappe_boot_user_can(state.frappe_boot.as_ref(), "can_create", "Number Card"));
    if !builder {
        let defaults = crate::frappe_views::dashboard::DynamicContext::from_boot(
            state.frappe_boot.as_ref().unwrap_or(&serde_json::Value::Null), String::new(),
        );
        if !defaults.default_company.is_empty() {
            filters.entry("company").or_insert_with(|| defaults.default_company.into());
        }
    }
    if !builder && name == "General Ledger" {
        // Desk derives this checkbox from the boot setting. The report uses it to order entries.
        let disabled = state.frappe_boot.as_ref().is_some_and(|boot| {
            frappe_boolish(boot["sysdefaults"].get("disable_include_dimensions"))
        });
        filters.entry("include_dimensions").or_insert_with(|| serde_json::json!(if disabled { 0 } else { 1 }));
    }
    desk.report.begin_route_load(if builder { format!("Report: {name}") } else { name.to_owned() }, builder);
    if builder {
        desk.report.state_mut().ref_doctype = name.to_owned();
    }
    let Some(client) = state.erp_client.clone() else {
        desk.report.state_mut().is_loading = false;
        desk.report.state_mut().error_message = Some("Sign in to load reports".into());
        sync_report_to_ui(app, desk);
        return;
    };
    sync_report_to_ui(app, desk);
    let route = desk.router.current().clone();
    if let Some((_, columns)) = state.desk_loads.report_columns.iter().find(|(key, _)| key == &route) {
        apply_report_columns(app, columns.iter().cloned());
    }
    let options = match &route {
        Route::ListReport { options, .. } => options.clone(),
        _ => Vec::new(),
    };
    let report_settings = ReportSettingsLoad::next(&state.desk_loads);
    let mut report = desk.report.for_run();
    let metadata = state.frappe_metadata.get(name).cloned().filter(|_| builder);
    let name = name.to_owned();
    let write_revision = state.desk_loads.write_revision;
    spawn_desk_load(app, &state.desk_loads.report, move || {
        if builder {
            let mut request = ReportBuilderRequest::new(&name, vec!["name".into()]);
            request.page_length = 20;
            request.order_by = Some("creation desc".into());
            report.configure_report_builder(request);
            if let Ok((metadata, _)) = super::route_cache::load_metadata(&client, &name, metadata) {
                if let Some(meta) = frappe_root_meta(&metadata, &name) {
                    let settings = {
                        let _locked = report_settings.lock.lock().expect("Report settings lock");
                        client.get_user_settings(&name).ok().map(serde_json::Value::Object)
                            .or_else(|| super::tree::frappe_user_settings(&metadata))
                    };
                    let mut view = settings.as_ref().and_then(|settings| settings["Report"].as_object())
                        .cloned().unwrap_or_default();
                    if !options.is_empty() {
                        view.insert("filters".into(), report_route_filters(&name, &metadata, &options));
                    }
                    report.set_builder_columns(report_builder_fields(&meta), meta, &metadata, Some(&serde_json::Value::Object(view)));
                    if let Some((_, group)) = options.iter().find(|(key, _)| key == "_group_by") {
                        report.apply_builder_group_url(group);
                    }
                }
            }
            report_settings.run(&mut report, &client, false);
        } else if matches!(entry, ReportEntry::WorkspaceChart) {
            let _ = report.open_query_report_from_chart(&client, &name, &filters);
        } else {
            let _ = report.open_query_report_with_filters(&client, &name, &filters);
        }
        report
    }, move |app, state, desk, mut report| {
        report.state_mut().available_reports = std::mem::take(&mut desk.report.state_mut().available_reports);
        desk.report = report;
        sync_builder_group_route(app, desk);
        if let Some(result) = desk.report.state().result.as_ref()
            .filter(|_| state.desk_loads.write_revision == write_revision)
        {
            let columns = result.columns.iter().map(|col| crate::frappe_report::GridColumnDto {
                fieldname: col.fieldname.clone(), filter_value: String::new(), label: col.label.clone(), numeric: col.is_numeric(), width_px: col.width,
            }).collect();
            let pages = &mut state.desk_loads.report_columns;
            pages.retain(|(key, _)| key != &route);
            if pages.len() >= 8 { pages.pop_front(); }
            pages.push_back((route, columns));
        }
        sync_report_to_ui(app, desk);
        if desk.report.state().result.is_none() {
            let current = desk.router.current();
            if let Some((_, columns)) = state.desk_loads.report_columns.iter().find(|(key, _)| key == current) {
                apply_report_columns(app, columns.iter().cloned());
            }
        }
    });
}

fn run_report_async(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, ignore_prepared: bool) {
    let mut report = desk.report.for_run();
    if report.wait_for_required_filters() {
        state.desk_loads.report.bump();
        desk.report.finish_run(report);
        sync_report_to_ui(app, desk);
        return;
    }
    run_report_page_async(app, state, desk, report, ignore_prepared);
}

fn run_report_page_async(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
    mut report: crate::frappe_report::ReportController,
    ignore_prepared: bool,
) {
    let Some(client) = state.erp_client.clone() else { return };
    desk.report.state_mut().is_loading = true;
    app.set_report_is_loading(true);
    let report_settings = ReportSettingsLoad::next(&state.desk_loads);
    spawn_desk_load(app, &state.desk_loads.report, move || {
        report_settings.run(&mut report, &client, ignore_prepared);
        report
    }, |app, _, desk, report| {
        let succeeded = report.state().result.is_some();
        desk.report.finish_run(report);
        if succeeded {
            sync_builder_group_route(app, desk);
        }
        sync_report_to_ui(app, desk);
    });
}

fn sync_builder_group_route(app: &AppWindow, desk: &mut FullDeskControllers) {
    if desk.report.state().result.is_none() { return; }
    let Route::ListReport { doctype, .. } = desk.router.current() else { return };
    let Some(options) = desk.report.builder_search_options() else { return };
    let route = Route::ListReport { doctype: doctype.clone(), options };
    if desk.router.current() != &route {
        app.set_shell_desk_path(route.format().into());
        desk.router.replace_current(route);
    }
}

fn report_route_filters(
    root: &str,
    metadata: &serde_json::Value,
    options: &[(String, String)],
) -> serde_json::Value {
    use serde_json::{json, Value};
    let docs = super::boot::frappe_meta_docs(metadata);
    let mut rows = Vec::new();
    for (key, raw) in options {
        if key == "_group_by" { continue; }
        let (doctype, field) = if let Some((doctype, field)) = key.split_once('.') {
            (doctype, field)
        } else if matches!(key.as_str(), "name" | "owner" | "creation" | "modified" | "modified_by" |
            "docstatus" | "idx" | "_assign" | "_liked_by" | "_user_tags") {
            (root, key.as_str())
        } else {
            let has_field = |doc: &&Value| {
                super::boot::frappe_fields(doc).iter().any(|df| df["fieldname"].as_str() == Some(key))
            };
            let Some(doctype) = docs.iter().filter(|doc| doc["name"] == root).find(has_field)
                .or_else(|| docs.iter().find(has_field)).and_then(|doc| doc["name"].as_str()) else { continue };
            (doctype, key.as_str())
        };
        if let Ok(Value::Array(values)) = serde_json::from_str::<Value>(raw) {
            if values.first().is_some_and(Value::is_array) {
                rows.extend(values.iter().filter_map(|pair| {
                    Some(json!([doctype, field, pair.get(0)?.as_str()?, pair.get(1)?]))
                }));
            } else if let [Value::String(operator), value] = values.as_slice() {
                rows.push(json!([doctype, field, operator, value]));
            }
        } else if matches!(field, "_assign" | "_liked_by") {
            rows.push(json!([doctype, field, "like", format!("%{raw}%")]));
        } else {
            rows.push(json!([doctype, field, "=", raw]));
        }
    }
    Value::Array(rows)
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
    let Some(client) = state.erp_client.clone() else {
        sync_views_to_ui(app, desk);
        return;
    };
    let mut views = desk.views.clone();
    set_active_view_loading(&mut desk.views, true);
    sync_views_to_ui(app, desk);
    spawn_desk_load(app, &state.desk_loads.view, move || {
        job(&mut views, &client);
        set_active_view_loading(&mut views, false);
        views
    }, |app, _, desk, mut views| {
        if matches!(desk.router.current(), Route::Print { .. }) {
            views.error_dialog = std::mem::take(&mut desk.views.error_dialog);
        }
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
            apply_router_route(app, desk.router.current(), desk.router.can_go_back(), desk.router.can_go_forward());
        }
        desk.views = views;
        sync_views_to_ui(app, desk);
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

fn adopt_named_dashboard_identity(views: &mut FrappeViewsController, name: &str) {
    if !views.dashboard.named_dashboard || views.dashboard.dashboard_name != name {
        views.dashboard.chart_choices.clear();
    }
    views.dashboard.named_dashboard = true;
    views.dashboard.dashboard_name = name.to_owned();
}

fn load_view_route(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, route: &Route) {
    if let Route::NamedDashboard { name } = route {
        let name = name.clone();
        desk.views.active_view = FrappeViewMode::Dashboard;
        adopt_named_dashboard_identity(&mut desk.views, &name);
        desk.views.error_dialog.clear();
        queue_view_work(app, state, desk, move |views, client| {
            let _ = views.open_named_dashboard(&name, Some(client));
        });
        return;
    }
    let (doctype, mode) = match route {
        Route::Dashboard { doctype } => (doctype, FrappeViewMode::Dashboard),
        Route::Kanban { doctype, board } => {
            desk.views.kanban.active_board_name = board.clone();
            (doctype, FrappeViewMode::Kanban)
        }
        Route::Calendar { doctype } => {
            desk.views.calendar.system_zone = state.frappe_boot.as_ref()
                .and_then(|boot| boot.pointer("/time_zone/system"))
                .and_then(serde_json::Value::as_str)
                .and_then(|zone| zone.parse().ok());
            (doctype, FrappeViewMode::Calendar)
        }
        Route::Print { doctype, name, format } => {
            desk_print::prepare(state, desk, doctype, name, format);
            // The startup filter warning belongs to a print route opened at launch.
            if !desk.router.can_go_back() {
                desk_print::load_startup_warning(app, state, desk);
            }
            (doctype, FrappeViewMode::PrintPreview)
        }
        _ => return,
    };
    if matches!(mode, FrappeViewMode::Kanban | FrappeViewMode::Calendar) {
        let meta = state.frappe_metadata.get(doctype)
            .and_then(|payload| frappe_root_meta(payload, doctype)).unwrap_or_default();
        page_head::project(app, doctype, &meta, state.frappe_boot.as_ref());
    }
    desk.views.active_doctype = doctype.clone();
    desk.views.active_view = mode;
    desk.views.error_dialog.clear();
    let startup_context = (mode == FrappeViewMode::Kanban
        && !desk.views.startup_warning_checked)
        .then(|| crate::frappe_views::dashboard::DynamicContext::from_boot(
            state.frappe_boot.as_ref().unwrap_or(&serde_json::Value::Null),
            String::new(),
        ));
    let route = route.clone();
    let doctype = doctype.clone();
    queue_view_work(app, state, desk, move |views, client| {
        if let Route::Print { name, .. } = route {
            let _ = views.open_print_preview(&doctype, &name, Some(client));
        } else {
            let _ = views.switch_view(mode, &doctype, Some(client));
        }
        if let Some(context) = startup_context {
            views.startup_warning_checked = true;
            views.error_dialog = crate::frappe_views::dashboard::startup_filter_error(client, &context)
                .unwrap_or_default();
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
            layout_columns: state.frappe_list_layout_columns.clone(),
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

fn update_list_window(app: &AppWindow, state: &mut PilotState, window: (usize, usize)) {
    if app.get_current_screen() == 5 && state.desk_loads.list_window != Some(window) {
        state.desk_loads.list_window = Some(window);
        super::list::sync_list_window(app, state);
    }
}

fn restore_list_view(state: &mut PilotState, desk: &mut FullDeskControllers, doctype: &str, view: ListViewState) {
    state.frappe_filter = view.search;
    state.frappe_filters = view.filters;
    state.frappe_list_preferences_doctype = doctype.to_owned();
    state.frappe_list_saved_filters = view.saved_filters;
    state.frappe_list_layout_columns = view.layout_columns;
    state.frappe_sort_field = view.sort_field;
    state.frappe_sort_ascending = view.sort_ascending;
    state.frappe_page_size = view.page_size;
    state.frappe_limit = view.limit;
    state.desk_loads.list_scroll_to_restore = Some(view.scroll_y);
    if let Some(filters) = view.route_filters {
        apply_list_route_filters(state, desk, filters);
    }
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
    crate::runtime::perf_trace::start(&route.desk_path().unwrap_or_default());
    app.set_shell_busy(false);
    state.desk_loads.invalidate();
    desk.view_generation.bump();
    reset_form_view(app, state, desk);
    clear_list_route_filters(state, desk);
    app.set_frappe_list_scroll_y(0.0);
    state.frappe_list_preferences_doctype.clear();
    match (&route, desk.router.current_view().clone()) {
        (Route::List { doctype }, RouteViewState::List(view)) => {
            restore_list_view(state, desk, doctype, view);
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
    apply_route_context(state, desk, &route);
    restore_route_context(app, state, desk, &route);
    enter_counter_route(app, state, desk, &route);
    desk_services::record_recent_route(desk, route);
    app.set_frappe_active_workspace(state.frappe_active_workspace.clone().into());
    desk.reveal_active_sidebar_section();
    sync_route_sidebar(app, desk);
    true
}

pub struct FullDeskControllers {
    pub workspace: WorkspaceController,
    session_store: std::sync::Arc<dyn crate::app_state::SessionCredentialStore>,
    pub report: ReportController,
    pub write: FrappeWriteController,
    update_items: Option<update_items::UpdateItems>,
    source_picker: Option<source_picker::SourcePicker>,
    source_search: RouteGeneration,
    procurement_dialog: Option<procurement::PurchaseOrderDialog>,
    pub views: FrappeViewsController,
    report_window: std::cell::Cell<(usize, usize)>,
    pub active_doctype: String,
    pub active_document: String,
    login_generation: RouteGeneration,
    view_generation: RouteGeneration,
    form_draft: FormDraft,
    pending_attachments: attachments::PendingAttachments,
    pending_item_uoms: RefCell<std::collections::VecDeque<crate::frappe_write::state::GridLinkCell>>,
    payment_schedules: Vec<serde_json::Value>,
    payment_allocate: Cell<Option<i64>>,
    payment_save_after_account: bool,
    item_variant_dialog: Option<item_variants::VariantDialog>,
    party_link_role: Option<party_configuration::PartyRole>,
    workspace_generation: RouteGeneration,
    workspace_request: Option<String>,
    pending_workspace_cards: Option<HashSet<usize>>,
    workspace_chart_dialog: Option<crate::frappe_workspace::chart_filters::ChartFilterDialog>,
    pub router: Router,
    list_route_filters: Option<Vec<serde_json::Value>>,
    /// Route requested at startup (KHITMEE_INITIAL_SCREEN) while auto-login is in flight;
    /// restored (with its data load) once the async login succeeds.
    pending_initial_route: Option<Route>,
    pub(crate) pending_desk_path: Option<String>,
    pub(crate) saved_route_tables: super::router::RouteTables,
    pub(crate) sidebar_pending: bool,
    sidebar_generation: RouteGeneration,
    sidebar: sidebar::DeskSidebar,
    next_sidebar_shell: Option<Option<String>>,
    pub(crate) uncommitted_tax_account: Option<crate::frappe_write::state::GridLinkCell>,
    pending_tax_accounts: std::collections::VecDeque<(crate::frappe_write::state::GridLinkCell, String)>,
}

impl FullDeskControllers {
    fn reveal_active_sidebar_section(&mut self) {
        if let Some(section) = self.sidebar.active_section(self) {
            self.sidebar.sections.insert(section, true);
        }
    }

    pub(crate) fn path_with_sidebar(&self, route: &Route) -> String {
        let path = crate::app_state::route_to_frappe_path(route);
        if route == self.router.current() && !matches!(route, Route::Home { .. }) {
            if let (Some(shell), Some(suffix)) = (self.sidebar.current_shell(self), path.strip_prefix("/app/")) {
                return format!("/app/{}/{suffix}", super::router::frappe_shell_slug(shell));
            }
        }
        path
    }

    pub(crate) fn restore_sidebar_sections(&mut self, sections: std::collections::BTreeMap<String, bool>) {
        self.sidebar.sections = sections;
    }

    pub(crate) fn sidebar_sections(&self) -> &std::collections::BTreeMap<String, bool> {
        &self.sidebar.sections
    }

    pub fn new(
        default_server_url: &str,
        session_store: std::sync::Arc<dyn crate::app_state::SessionCredentialStore>,
    ) -> Self {
        let today = crate::frappe_views::calendar::tape_clock()
            .map_or_else(|| Local::now().date_naive(), |(date, _)| date);
        Self {
            workspace: WorkspaceController::new(default_server_url),
            session_store,
            report: ReportController::new("MMK"),
            write: FrappeWriteController::new(),
            update_items: None,
            source_picker: None,
            source_search: RouteGeneration::default(),
            procurement_dialog: None,
            views: FrappeViewsController::new("Sales Invoice", today),
            report_window: std::cell::Cell::new((0, 24)),
            active_doctype: "Sales Invoice".to_owned(),
            active_document: String::new(),
            login_generation: RouteGeneration::default(),
            view_generation: RouteGeneration::default(),
            form_draft: FormDraft::default(),
            uncommitted_tax_account: None,
            pending_tax_accounts: Default::default(),
            pending_attachments: attachments::PendingAttachments::default(),
            pending_item_uoms: Default::default(),
            payment_schedules: Vec::new(),
            payment_allocate: Cell::new(None),
            payment_save_after_account: false,
            item_variant_dialog: None,
            party_link_role: None,
            workspace_generation: RouteGeneration::default(),
            workspace_request: None,
            pending_workspace_cards: None,
            workspace_chart_dialog: None,
            router: Router::default(),
            list_route_filters: None,
            pending_initial_route: None,
            pending_desk_path: None,
            saved_route_tables: super::router::RouteTables::new(),
            sidebar_pending: false,
            sidebar_generation: RouteGeneration::default(),
            sidebar: sidebar::DeskSidebar::default(),
            next_sidebar_shell: None,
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
    let (server_url, username, password, remember_server, generation, store, defer_defaults) = {
        let mut desk_ref = desk.borrow_mut();
        let (server_url, username, password) = desk_ref.workspace.begin_login()?;
        let remember_server = desk_ref.workspace.login.remember_server;
        let generation = desk_ref.login_generation.bump();
        let defer_defaults = match desk_ref.pending_desk_path.as_deref() {
            Some(path) => matches!(path, "/app" | "/app/home"),
            None => desk_ref.pending_initial_route.as_ref()
                .is_none_or(|route| matches!(route, Route::Home { .. })),
        };
        (
            server_url,
            username,
            password,
            remember_server,
            generation,
            desk_ref.session_store.clone(),
            defer_defaults,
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
                let outcome = match stored {
                    Some(stored) => crate::app_state::save_stored_session(store.as_ref(), &stored),
                    None => crate::app_state::delete_stored_session(store.as_ref())
                        .and(Err("ERP login did not return a session cookie".into())),
                };
                if let Err(error) = outcome {
                    eprintln!("khitmee-desktop: {error}");
                }
            }
            Ok(AuthenticatedSession::load(client, session, defer_defaults))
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
        let AuthenticatedSession { client, session, boot, cached_boot } = authenticated;
        let stale = boot.clone().filter(|_| cached_boot).map(|boot| (client.clone(), boot));
        state.borrow_mut().frappe_boot = boot;
        {
            let mut desk_ref = desk.borrow_mut();
            desk_ref.workspace.login.username = session.user.clone();
            desk_ref.workspace.attach_authenticated_client(client, session);
            sync_login_to_ui(app, &desk_ref);
        }
        finish_authenticated_navigation(app, &state, &desk);
        if let Some((client, boot)) = stale {
            revalidate_boot(app, client, boot);
        }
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
        desk.next_sidebar_shell = Some(sidebar::shell_from_path(state.frappe_boot.as_ref(), &path));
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
        desk_ref.next_sidebar_shell = pending_path.as_deref()
            .map(|path| sidebar::shell_from_path(state_ref.frappe_boot.as_ref(), path));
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
        if let Some(client) = state_ref.erp_client.clone() {
            super::sale_posting::recover_pending_counter_state(app, &mut state_ref, &client);
        }
        load_desk_route(app, &mut state_ref, &mut desk_ref, route, false);
        sync_workspace_to_ui(app, &desk_ref);
        if let Route::Home { workspace } = desk_ref.router.current() {
            let boot = state_ref.frappe_boot.as_ref();
            let target = if workspace.is_empty() {
                let items = boot.and_then(|boot| boot.get("workspaces"))
                    .map(parse_workspace_sidebar_items).unwrap_or_default();
                landing_workspace(boot, &items)
            } else {
                workspace.clone()
            };
            if !target.is_empty() {
                let _ = start_workspace_page(app, &mut desk_ref, &target);
            }
        }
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
    let (cached_boot, cached_items) = WORKSPACE_ASYNC_CONTEXT.with(|slot| {
        let slot = slot.borrow();
        let Some((state, _)) = slot.as_ref() else { return (None, Vec::new()) };
        let state = state.borrow();
        let items = state.frappe_boot.as_ref().and_then(|boot| boot.get("workspaces"))
            .map(parse_workspace_sidebar_items)
            .unwrap_or_default();
        (state.frappe_boot.clone(), items)
    });
    {
        let mut desk_ref = desk.borrow_mut();
        // The authenticated boot payload already carries workspace navigation.
        // Publish it before waiting for the separate system-defaults request.
        if desk_ref.workspace.workspace.sidebar_items.is_empty() && !cached_items.is_empty() {
            desk_ref.workspace.workspace.set_sidebar_items(cached_items.clone());
        }
        sync_workspace_to_ui(app, &desk_ref);
    }
    spawn_erp(
        app.as_weak(),
        move || {
            let boot = cached_boot.is_none().then(|| khitmee_erp::views::retry_when_busy(|| client.app_html()).ok())
                .flatten()
                .and_then(|html| crate::frappe_core::boot::frappe_extract_boot(&html));
            let mut items = boot.as_ref().and_then(|boot| boot.get("workspaces"))
                .map(parse_workspace_sidebar_items)
                .unwrap_or(cached_items);
            if items.is_empty() {
                items = khitmee_erp::views::retry_when_busy(|| client.workspace_sidebar_items())
                    .map_err(|err| workspace_async_error(err.as_ref()))?;
            }
            let assets = boot.as_ref().or(cached_boot.as_ref())
                .map(|boot| sidebar::load_assets(&client, boot)).unwrap_or_default();
            Ok((items, boot, client.system_defaults(), assets))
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
    start_workspace_page(app, &mut desk.borrow_mut(), workspace_name)
}

fn start_workspace_page(app: &AppWindow, desk: &mut FullDeskControllers, workspace_name: &str) -> Result<(), String> {
    if desk.workspace_request.as_deref() == Some(workspace_name) {
        return Ok(());
    }
    let client = desk.workspace.begin_select_workspace()?;
    let user = desk.workspace.login.logged_user.clone().unwrap_or_else(|| client.username().to_owned());
    let generation = desk.workspace_generation.bump();
    let workspace_name = workspace_name.to_owned();
    desk.workspace_request = Some(workspace_name.clone());
    desk.pending_workspace_cards = None;
    app.set_workspace_loading(true);
    app.set_workspace_error_message("".into());
    let weak = app.as_weak();
    spawn_erp(
        app.as_weak(),
        move || {
            let cached = super::route_cache::cached_home(&client, &workspace_name);
            let progressive = cached.is_none() && workspace_name.eq_ignore_ascii_case("Home");
            if let Some(page) = cached {
                let _ = weak.upgrade_in_event_loop(move |app| dispatch_workspace_async_message(
                    &app, WorkspaceAsyncMessage::CachedHome { generation, page },
                ));
            }
            khitmee_erp::views::retry_when_busy(|| client.workspace_desktop_page(&workspace_name))
                .map(|mut page| {
                    if progressive {
                        let page = page.clone();
                        let _ = weak.upgrade_in_event_loop(move |app| dispatch_workspace_async_message(
                            &app, WorkspaceAsyncMessage::WorkspaceLayout { generation, page },
                        ));
                    }
                    let publish = |widget| {
                        let _ = weak.upgrade_in_event_loop(move |app| dispatch_workspace_async_message(
                            &app, WorkspaceAsyncMessage::WorkspaceWidget { generation, widget },
                        ));
                    };
                    WorkspaceController::hydrate_workspace_page(
                        &client, &user, &mut page, progressive.then_some(&publish as &(dyn Fn(WorkspaceWidget) + Sync)),
                    );
                    super::route_cache::save_home(&client, &page);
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

fn clear_route_cache(state: &mut PilotState) {
    state.desk_loads.invalidate();
    state.desk_loads = DeskLoads::default();
    state.frappe_boot = None;
    state.frappe_list_preferences_doctype.clear();
    state.frappe_list_saved_filters = None;
    state.frappe_list_layout_columns = None;
    state.frappe_metadata.clear();
    state.frappe_currency_symbols.clear();
    state.frappe_icon_sprites.clear();
    state.frappe_icon_cache.clear();
    state.frappe_current_document_payload = None;
}

fn force_session_expired(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    crate::runtime::services::notifications::stop(app);
    app.set_frappe_form_busy(false);
    app.set_frappe_focus_field("".into());
    attachments::reset_panel(app);
    {
        let mut desk_ref = desk.borrow_mut();
        desk_ref.login_generation.bump();
        desk_ref.view_generation.bump();
        desk_ref.workspace_generation.bump();
        desk_ref.workspace_request = None;
        desk_ref.pending_workspace_cards = None;
        desk_ref.write.state.quick_entry.close();
        desk_ref.write.state.confirm_dialog.close();
        if let Some(client) = desk_ref.workspace.client() {
            super::route_cache::forget_boot(client);
        }
        desk_ref
            .workspace
            .expire_local_session("Session expired, please sign in again");
        desk_ref.sidebar_pending = false;
        desk_ref.sidebar_generation.bump();
        desk_ref.sidebar.install(None, &Default::default());
        sync_login_to_ui(app, &desk_ref);
        sync_workspace_to_ui(app, &desk_ref);
        sync_awesomebar_to_ui(app, &desk_ref);
        sync_write_dialogs_to_ui(app, &desk_ref);
    }
    let mut state_ref = state.borrow_mut();
    clear_counter_session_preserving_pending(app, &mut state_ref);
    state_ref.erp_client = None;
    clear_route_cache(&mut state_ref);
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
                let mut stale = None;
                let result = result.map(|authenticated| {
                    if authenticated.cached_boot {
                        stale = authenticated.boot.clone().map(|boot| (authenticated.client.clone(), boot));
                    }
                    state.borrow_mut().frappe_boot = authenticated.boot;
                    (authenticated.client, authenticated.session)
                });
                let outcome = desk_ref
                    .workspace
                    .finish_login(result, &username, remember_server);
                sync_login_to_ui(app, &desk_ref);
                outcome.map(|_| stale)
            };
            app.set_startup_connecting(false);
            if let Ok(stale) = outcome {
                finish_authenticated_navigation(app, state, desk);
                if let Some((client, boot)) = stale {
                    revalidate_boot(app, client, boot);
                }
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
                    Ok((items, boot, defaults, assets)) => {
                        let mut state = state.borrow_mut();
                        if let Some(boot) = boot {
                            state.frappe_boot = Some(boot);
                        }
                        state.sysdefaults = defaults;
                        crate::format::set_site_sysdefaults(state.sysdefaults.clone());
                        desk_ref.sidebar.install(state.frappe_boot.as_ref(), &assets);
                        desk_ref.reveal_active_sidebar_section();
                        desk_services::install_boot(app, &mut desk_ref, state.frappe_boot.as_ref());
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
                let (pending, loaded) = {
                    let desk = desk.borrow();
                    (
                        desk.workspace_request.as_deref() == Some(target.as_str()),
                        desk.workspace.workspace.current_page.as_ref().is_some_and(|page| page.name == target),
                    )
                };
                if loaded && !pending {
                    crate::runtime::perf_trace::data_applied(app.window());
                }
                if !pending && (target.is_empty() || loaded || start_workspace_page_async(app, desk, &target).is_err()) {
                    desk_services::start_notifications(
                        app, &desk.borrow(), state.borrow().frappe_boot.as_ref(),
                    );
                }
            }
        }
        WorkspaceAsyncMessage::CachedHome { generation, page } => {
            let mut desk = desk.borrow_mut();
            if desk.workspace_generation.is_current(generation)
                && matches!(desk.router.current(), Route::Home { .. })
            {
                let _ = desk.workspace.finish_select_workspace(Ok(page));
                sync_workspace_to_ui(app, &desk);
                crate::runtime::perf_trace::data_applied(app.window());
            }
        }
        WorkspaceAsyncMessage::WorkspaceLayout { generation, mut page } => {
            let mut desk = desk.borrow_mut();
            if desk.workspace_generation.is_current(generation)
                && matches!(desk.router.current(), Route::Home { .. })
            {
                add_workspace_shortcuts(&mut page, state.borrow().frappe_boot.as_ref());
                desk.pending_workspace_cards = Some((0..page.number_cards.len()).collect());
                let _ = desk.workspace.finish_select_workspace(Ok(page));
                sync_workspace_to_ui(app, &desk);
                sync_awesomebar_to_ui(app, &desk);
                crate::runtime::perf_trace::home_layout_applied();
            }
        }
        WorkspaceAsyncMessage::WorkspaceWidget { generation, widget } => {
            let mut desk = desk.borrow_mut();
            if desk.workspace_generation.is_current(generation)
                && matches!(desk.router.current(), Route::Home { .. })
            {
                apply_workspace_widget(app, &mut desk, widget);
            }
        }
        WorkspaceAsyncMessage::WorkspacePage { generation, result } => {
            let mut expired = false;
            {
                let mut desk_ref = desk.borrow_mut();
                if !desk_ref.workspace_generation.is_current(generation) {
                    return;
                }
                desk_ref.workspace_request = None;
                let result = match result {
                    Ok(mut page) => {
                        add_workspace_shortcuts(&mut page, state.borrow().frappe_boot.as_ref());
                        Ok(page)
                    }
                    Err(err) => {
                        expired = err.session_expired;
                        Err(err.message)
                    }
                };
                if !expired {
                    let needs_sync = desk_ref.pending_workspace_cards.take().is_none_or(|cards| !cards.is_empty())
                        || desk_ref.workspace.workspace.loading
                        || result.as_ref().ok() != desk_ref.workspace.workspace.current_page.as_ref();
                    let loaded = desk_ref.workspace.finish_select_workspace(result).is_ok();
                    if loaded {
                        let workspace = desk_ref.workspace.workspace.active_workspace.clone();
                        desk_services::record_recent_route(&mut desk_ref, Route::Home { workspace });
                    }
                    if needs_sync || !loaded {
                        sync_workspace_to_ui(app, &desk_ref);
                    }
                    sync_awesomebar_to_ui(app, &desk_ref);
                    if loaded && !desk_ref.sidebar_pending && matches!(desk_ref.router.current(), Route::Home { .. }) {
                        crate::runtime::perf_trace::data_applied(app.window());
                    }
                }
            }
            if expired {
                force_session_expired(app, state, desk);
            } else if !desk.borrow().sidebar_pending {
                // Home and Notification Log share the bench's request pool.
                // Start maintenance after the first workspace load has settled.
                desk_services::start_notifications(
                    app, &desk.borrow(), state.borrow().frappe_boot.as_ref(),
                );
            }
        }
    }
}

fn add_workspace_shortcuts(page: &mut WorkspacePage, boot: Option<&serde_json::Value>) {
    let links = frappe_sidebar_nav_items(boot, &page.name, "", |_| slint::Image::default());
    for (link, doctype) in links {
        let Some(doctype) = doctype else { continue };
        if page.shortcuts.iter().any(|shortcut| shortcut.link_to == doctype && shortcut.label == link.label.as_str()) {
            continue;
        }
        page.shortcuts.push(WorkspaceShortcut {
            label: link.label.to_string(),
            link_to: doctype,
            shortcut_type: "DocType".into(),
            color: String::new(),
            stats_filter: String::new(),
            format: String::new(),
            count_text: String::new(),
            doc_view: "List".into(),
        });
    }
}

fn apply_workspace_widget(app: &AppWindow, desk: &mut FullDeskControllers, widget: WorkspaceWidget) {
    let Some(pending_cards) = &mut desk.pending_workspace_cards else { return };
    let Some(page) = desk.workspace.workspace.current_page.as_mut() else { return };
    match widget {
        WorkspaceWidget::NumberCard(index, card) => {
            let previous = &page.number_cards[index];
            let height_changed = card.comparison.is_empty() != previous.comparison.is_empty()
                && !page.number_cards.iter().enumerate().any(|(other, card)| {
                    other != index && !card.comparison.is_empty()
                });
            page.number_cards[index] = card;
            pending_cards.remove(&index);
            let snapshot = desk.workspace.snapshot();
            if let Some(card) = snapshot.number_cards.into_iter().nth(index) {
                app.get_workspace_number_cards().set_row_data(index, workspace_number_card_item(card, true));
            }
            if height_changed {
                sync_workspace_rows(app, snapshot.rows);
            }
        }
        WorkspaceWidget::ShortcutCount(index, count) => {
            page.shortcuts[index].count_text = count;
            if let Some(tile) = desk.workspace.snapshot().shortcuts.into_iter().nth(index) {
                app.get_workspace_shortcuts().set_row_data(index, workspace_shortcut_tile(tile));
            }
        }
        WorkspaceWidget::Chart(index, chart) => {
            page.charts[index] = chart;
            if let Some(chart) = desk.workspace.snapshot().charts.into_iter().nth(index) {
                app.get_workspace_charts().set_row_data(index, workspace_chart_card(chart));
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

#[derive(Default)]
struct FormDraft {
    id: u64,
    pending: Cell<bool>,
    pending_item_stock: Cell<bool>,
    pending_item_links: RefCell<std::collections::VecDeque<master_fields::PendingLink>>,
}

impl FormDraft {
    fn open(&mut self) {
        self.id = self.id.wrapping_add(1);
        self.pending.set(false);
        self.pending_item_stock.set(false);
        self.pending_item_links.get_mut().clear();
    }

    fn begin_operation(&self) -> bool {
        !self.pending.replace(true)
    }
}

#[derive(Clone)]
struct FormView {
    session: u64,
    generation: u64,
    draft: u64,
    screen: i32,
    route: Route,
}

impl FormView {
    fn capture(desk: &FullDeskControllers, screen: i32) -> Self {
        Self {
            session: desk.login_generation.current(),
            generation: desk.view_generation.current(),
            draft: desk.form_draft.id,
            screen,
            route: desk.router.current().clone(),
        }
    }

    fn is_current(&self, desk: &FullDeskControllers, screen: i32) -> bool {
        desk.login_generation.is_current(self.session)
            && desk.view_generation.is_current(self.generation)
            && desk.form_draft.id == self.draft
            && desk.router.current() == &self.route
            && screen == self.screen
    }

    fn finish_operation(
        &self,
        desk: &FullDeskControllers,
        screen: i32,
        invalidate_confirmed_write: impl FnOnce(),
    ) -> bool {
        if !desk.login_generation.is_current(self.session) {
            return false;
        }
        // A committed write belongs to the session even if its form has closed.
        invalidate_confirmed_write();
        self.is_current(desk, screen) && desk.form_draft.pending.replace(false)
    }
}

fn reset_form_view(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    app.set_item_stock_dialog_open(false);
    app.set_item_valuation_cancel_value("".into());
    app.set_item_uom_lookup_pending(false);
    desk.pending_item_uoms.get_mut().clear();
    app.set_item_opening_stock_open(false);
    app.set_customer_credit_open(false);
    desk.form_draft.open();
    desk.uncommitted_tax_account = None;
    desk.pending_tax_accounts.clear();
    state.frappe_section_overrides.clear();
    state.desk_loads.form.bump();
    state.desk_loads.form_feedback = None;
    app.set_frappe_reconciliation_job("".into());
    desk.write.state.confirm_dialog.close();
    desk.write.state.quick_entry.close();
    desk.write.state.link_popup.dismiss();
    desk.write.state.child_row_modal.close();
    app.set_frappe_form_busy(false);
    app.set_frappe_form_save_failed(false);
    attachments::reset_panel(app);
    desk.payment_schedules.clear();
    desk.payment_allocate.set(None);
    desk.payment_save_after_account = false;
    desk.item_variant_dialog = None;
    desk.party_link_role = None;
    app.set_pending_payment_amount_edit(Default::default());
    app.set_payment_schedule_dialog_open(false);
    app.set_delivery_date_dialog_open(false);
    app.set_purchase_return_prompt_open(false);
    app.set_request_transit_open(false);
    procurement::close(app, desk);
    app.set_confirm_dialog_open(false);
    app.set_quick_entry_open(false);
    app.set_payment_outstanding_action("".into());
    unreconcile::close(app);
    update_items::close(app, desk);
    source_picker::close(app, desk);
    app.set_link_popup_open(false);
    app.set_child_modal_open(false);
}

fn reactive_modal_field<'a>(
    state: &'a PilotState, desk: &'a FullDeskControllers, key: &str,
) -> Option<(&'a serde_json::Value, &'a crate::frappe_write::state::DialogFieldSpec)> {
    let modal = &desk.write.state.child_row_modal;
    let doc = state.frappe_current_document_payload.as_ref()?;
    let table = &modal.table_fieldname;
    let reactive = stock_entry::handles(doc, table, key) || journal_entry::handles(doc, table, key)
        || material_request::handles_row(doc, table, key)
        || exchange_rate_revaluation::handles(doc, table, key)
        || master_fields::handles_child(doc, table, key) || desk_writes::item_uom_cell(doc, table, key)
        || payment_reconciliation::handles_amount(doc, table, key)
        || (doc["doctype"] == "Stock Entry" && table == "items" && matches!(key, "s_warehouse" | "t_warehouse"));
    if !modal.open || modal.read_only || !reactive {
        return None;
    }
    let field = modal.fields.iter().find(|field| field.key == key && !field.read_only)?;
    Some((&doc[&modal.table_fieldname][modal.row_index][key], field))
}

pub(crate) fn spawn_form_operation<T: Send + 'static>(
    app: &AppWindow,
    desk: &FullDeskControllers,
    job: impl FnOnce() -> T + Send + 'static,
    complete: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) -> bool {
    spawn_form_job(app, desk, move || (job(), None), complete)
}

pub(super) fn spawn_form_write<T: Send + 'static>(
    app: &AppWindow,
    desk: &FullDeskControllers,
    job: impl FnOnce() -> Result<((String, String), T), String> + Send + 'static,
    complete: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, Result<T, String>)
        + Send + 'static,
) -> bool {
    spawn_form_job(app, desk, move || match job() {
        Ok((target, value)) => (Ok(value), Some(target)),
        Err(error) => (Err(error), None),
    }, complete)
}

fn flush_pending_tax_accounts(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    while !desk.form_draft.pending.get() {
        let Some((cell, account)) = desk.pending_tax_accounts.pop_front() else { break };
        if state.frappe_current_document_payload.as_ref()
            .and_then(|doc| cell.row(doc))
            .is_some_and(|row| row["account_head"] == account)
        {
            desk_writes::edit_tax_account(app, state, desk, cell.index);
        }
    }
}

fn spawn_form_job<T: Send + 'static>(
    app: &AppWindow,
    desk: &FullDeskControllers,
    job: impl FnOnce() -> (T, Option<(String, String)>) + Send + 'static,
    complete: impl FnOnce(&AppWindow, &mut PilotState, &mut FullDeskControllers, T) + Send + 'static,
) -> bool {
    if !desk.form_draft.begin_operation() {
        return false;
    }
    let view = FormView::capture(desk, app.get_current_screen());
    app.set_frappe_form_busy(true);
    spawn_erp(app.as_weak(), job, move |app, (result, write_target)| {
        with_desk_state(|state, desk| {
            let current = view.finish_operation(desk, app.get_current_screen(), || {
                if let Some((doctype, name)) = write_target {
                    super::route_cache::invalidate_after_write(&app, state, &doctype, &name);
                }
            });
            if current {
                app.set_frappe_form_busy(false);
                complete(&app, state, desk, result);
                if view.is_current(desk, app.get_current_screen()) {
                    flush_pending_tax_accounts(&app, state, desk);
                    master_fields::flush_pending_links(&app, state, desk);
                    if !desk.form_draft.pending.get() && desk.form_draft.pending_item_stock.take() {
                        item_stock::load_panel(&app, state, desk, 0);
                    }
                }
            }
        });
    });
    true
}

fn parse_dialog_number(input: &str) -> Option<f64> {
    crate::frappe_report::format::value_as_f64(&serde_json::json!(input))
        .filter(|value| value.is_finite())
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
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    name: SharedString,
) {
    if name.is_empty() || app.get_frappe_form_busy() {
        return;
    }
    if state.erp_client.is_none() {
        app.set_frappe_list_error_message("Could not open document: ERP login failed.".into());
        return;
    }
    let doctype = active_frappe_doctype(state).to_owned();
    state.frappe_active_tab = 0;
    state.frappe_form_dirty = false;
    navigate_and_load(app, state, desk, Route::Form { doctype, name: name.to_string() });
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
    spawn_form_write(
        app,
        desk,
        move || {
            let mut write = FrappeWriteController::new();
            let comment = write.submit_comment(&client, &doctype, &name, &text, &user, &display_name)?;
            Ok(((doctype, name), comment))
        },
        move |app, state, desk, result| match result {
            Ok(comment) => {
                let name = state.frappe_current_document.clone();
                desk.write.state.collaboration.comments.insert(0, comment);
                desk.write.state.collaboration.status_message = "Comment posted".to_owned();
                if from_panel {
                    app.set_comment_panel_comment_draft("".into());
                } else {
                    app.set_frappe_comment_draft("".into());
                }
                refresh_frappe_form(app, state, &name);
                super::form::set_form_feedback(app, state, "Comment posted");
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
    spawn_form_write(
        app,
        desk,
        move || {
            if let Some(description) = description {
                write.assign_form_user(&client, &doctype, &name, &user, &description, assign_to_me)?;
            } else {
                write.unassign_user(&client, &doctype, &name, &user)?;
            }
            Ok(((doctype, name), write.state.collaboration))
        },
        move |app, state, desk, result| match result {
            Ok(collaboration) => {
                super::form::set_form_feedback(app, state, &collaboration.status_message);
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
    desk.sidebar.project(app, desk);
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
    sync_workspace_rows(app, snap.rows);
    app.set_workspace_error_message(snap.error_message.into());
    let sidebar_items: Vec<_> = snap.sidebar_items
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
    app.set_workspace_sidebar_items(slint_model(sidebar_items));
    sync_route_sidebar(app, desk);
    app.set_workspace_shortcuts(slint_model(
        snap.shortcuts
            .into_iter()
            .map(workspace_shortcut_tile)
            .collect(),
    ));
    app.set_workspace_number_cards(slint_model(
        snap.number_cards
            .into_iter()
            .enumerate()
            .map(|(index, card)| workspace_number_card_item(card, !desk.pending_workspace_cards.as_ref().is_some_and(|cards| cards.contains(&index))))
            .collect(),
    ));
    app.set_workspace_link_groups(slint_model(
        snap.link_groups
            .into_iter()
            .map(|group| WorkspaceLinkCardGroup {
                title: group.title.into(),
                links: slint_model(group.links.into_iter().map(|link| WorkspaceLinkEntry {
                    report_filters: link.report_filters.into(),
                    label: link.label.into(),
                    link_to: link.link_to.into(),
                    link_type: link.link_type.into(),
                }).collect()),
            })
            .collect(),
    ));
    app.set_workspace_charts(slint_model(snap.charts.into_iter().map(workspace_chart_card).collect()));
}

fn sync_workspace_rows(app: &AppWindow, rows: Vec<Vec<WorkspaceBlock>>) {
    app.set_workspace_rows(slint_model(
        rows.into_iter().map(|blocks| WorkspaceRow { blocks: slint_model(blocks) }).collect(),
    ));
}

fn workspace_shortcut_tile(tile: WorkspaceShortcutViewModel) -> WorkspaceShortcutTile {
    WorkspaceShortcutTile {
        label: tile.label.into(),
        link_to: tile.link_to.into(),
        shortcut_type: tile.shortcut_type.into(),
        count_text: tile.count_text.into(),
        badge_theme: tile.badge_theme.into(),
        doc_view: tile.doc_view.into(),
        icon: tile.icon.into(),
    }
}

fn workspace_number_card_item(card: WorkspaceNumberCardViewModel, action_enabled: bool) -> WorkspaceNumberCardItem {
    WorkspaceNumberCardItem {
        name: card.name.into(),
        label: card.label.into(),
        value_text: card.value_text.into(),
        full_value_text: card.full_value_text.into(),
        subtitle: card.subtitle.into(),
        accent_theme: card.accent_theme.into(),
        document_type: card.document_type.into(),
        icon: card.icon.into(),
        action_enabled,
    }
}

fn workspace_chart_card(chart: WorkspaceChartCardViewModel) -> WorkspaceChartCard {
    WorkspaceChartCard {
        has_filter_dialog: chart.has_filter_dialog,
        chart_name: chart.chart_name.into(),
        label: chart.label.into(),
        source_label: chart.source_label.into(),
        chart_type: chart.chart_type.into(),
        summary_text: chart.summary_text.into(),
        legend_text: chart.legend_text.into(),
        ticks: slint_model(chart.ticks.into_iter().map(SharedString::from).collect()),
        points: slint_model(chart.points.into_iter().map(|point| WorkspaceChartPoint {
            label: point.label.into(),
            value_text: point.value_text.into(),
            ratio: point.ratio,
            show_label: point.show_label,
        }).collect()),
    }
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

fn apply_report_columns(app: &AppWindow, columns: impl Iterator<Item = crate::frappe_report::GridColumnDto>) {
    app.set_report_columns(slint_model(columns.map(|col| ReportGridColumn {
        fieldname: col.fieldname.into(), filter_value: col.filter_value.into(), label: col.label.into(), numeric: col.numeric, width: col.width_px,
    }).collect()));
}

fn apply_report_filters(app: &AppWindow, filters: Vec<crate::frappe_report::FilterRowDto>) {
    app.set_report_filters(slint_model(
        filters
            .into_iter()
            .map(|f| ReportFilterItem {
                fieldname: f.fieldname.into(),
                label: f.label.into(),
                fieldtype: f.fieldtype.into(),
                value: f.value.into(),
                checked: f.checked,
                mandatory: f.mandatory,
                options_text: f.options_text.into(),
                options: slint_model(f.options.into_iter().map(slint::SharedString::from).collect()),
                selected_index: f.selected_index,
                link_picker: f.link_picker,
            })
            .collect(),
    ));
}

fn apply_report_rows(app: &AppWindow, rows: Vec<crate::frappe_report::GridRowDto>, cells: Vec<crate::frappe_report::GridCellDto>) {
    app.set_report_rows(slint_model(
        rows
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
        cells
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
}

pub fn sync_report_to_ui(app: &AppWindow, desk: &FullDeskControllers) {
    let (first, size) = desk.report_window.get();
    let view = desk.report.project_view_window(first, size);
    app.set_report_name(view.report_name.into());
    app.set_report_type(view.report_type.into());
    app.set_report_uses_local_excel(desk.report.excel_uses_local_rows());
    app.set_report_meta_subtitle(view.meta_subtitle.into());
    app.set_report_is_loading(view.is_loading);
    app.set_report_error_message(view.error_message.into());
    app.set_report_status_message(view.status_message.into());
    app.set_report_skip_total_row(view.skip_total_row);
    app.set_report_sort_column_index(view.sort_column_index);
    app.set_report_sort_ascending(view.sort_ascending);
    let page = desk.report.builder_page();
    app.set_report_builder_doctype(desk.report.state().ref_doctype.as_str().into());
    app.set_report_builder_sort_label(desk.report.builder_sort_label().into());
    app.set_report_builder_filter_count(desk.report.builder_filter_count() as i32);
    app.set_report_builder_grouping(desk.report.builder_group_controls());
    app.set_report_builder_page_size(page.map_or(20, |(size, ..)| size as i32));
    app.set_report_builder_ascending(page.is_some_and(|(_, ascending, _)| ascending));
    app.set_report_grouped_filters(desk.report.state().grouped_filters);
    let chart = desk.report.chart_plot();
    app.set_report_has_dashboard_chart(app.get_report_can_set_chart() && !chart.kind.is_empty());
    app.set_report_chart(chart);
    app.set_report_builder_has_more(page.is_some_and(|(_, _, more)| more));
    apply_report_filters(app, view.filters);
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
    apply_report_columns(app, view.columns.into_iter());
    app.set_report_row_count(view.row_count as i32);
    apply_report_rows(app, view.rows, view.cells);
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
    let options: Vec<SharedString> = if matches!(spec.fieldtype.as_str(), "Select" | "Variant Number") {
        spec.options.split('\n')
            .filter(|option| spec.fieldtype != "Variant Number" || !option.is_empty())
            .map(|option| option.trim().into())
            .collect()
    } else {
        Vec::new()
    };
    let select_index = options.iter().position(|option| option.as_str() == spec.value)
        .map_or(-1, |index| index as i32);
    FrappeDialogField {
        key: spec.key.clone().into(),
        label: spec.label.clone().into(),
        value: spec.value.clone().into(),
        fieldtype: spec.fieldtype.clone().into(),
        options: spec.options.clone().into(),
        select_options: slint_model(options),
        select_index,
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
    app.set_link_popup_allow_clear(ws.link_popup.grid_cell.is_some()
        || stock_entry_actions::can_clear(&ws.quick_entry, &ws.link_popup.field_key));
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
    app.set_quick_entry_prompt_title(ws.quick_entry.title.clone().into());
    app.set_quick_entry_prompt_action(ws.quick_entry.primary_action.clone().into());
    app.set_quick_entry_description(ws.quick_entry.description.clone().into());
    app.set_quick_entry_doctype(ws.quick_entry.doctype.clone().into());
    app.set_quick_entry_error(ws.quick_entry.error_message.clone().into());
    app.set_quick_entry_busy(ws.quick_entry.busy);
    app.set_quick_entry_fields(slint_model(
        ws.quick_entry.fields.iter()
            .filter(|field| stock_selector::visible(&ws.quick_entry, &field.key))
            .map(dialog_field_to_slint).collect(),
    ));

    app.set_child_modal_open(ws.child_row_modal.open);
    app.set_child_modal_title(ws.child_row_modal.table_title.clone().into());
    app.set_child_modal_table(ws.child_row_modal.table_fieldname.clone().into());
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
    let cancel = matches!(ws.confirm_dialog.kind, Some(ConfirmActionKind::Cancel | ConfirmActionKind::BundleQuantity));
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
    app.set_dashboard_is_named(v.dashboard.named_dashboard);
    app.set_dashboard_title(v.dashboard.display_title().into());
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

    app.set_view_error_message(if v.active_view == FrappeViewMode::Kanban && !v.kanban.move_error.is_empty() {
        v.kanban.move_error.as_str()
    } else {
        v.error_dialog.as_str()
    }.into());
    app.set_calendar_sort_ascending(!v.calendar.sort_descending);
    app.set_calendar_sort_label(match v.calendar.sort_field.as_str() {
        "modified" => "Last Updated On",
        "name" => "ID",
        _ => "Created On",
    }.into());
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

    desk_print::sync(app, desk);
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
            navigate_and_load(app, state, desk, Route::Home { workspace: name });
        }
        WorkspaceNavigationTarget::DocTypeList { doctype, view } => {
            desk.active_doctype = doctype.clone();
            select_or_push_doctype(state, &doctype);
            match view.as_deref().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("tree") => load_desk_route(app, state, desk, Route::Tree { doctype }, true),
                Some("report") => {
                    let route = Route::list_report(doctype);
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
            load_desk_route(app, state, desk, Route::Tree { doctype }, true);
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
            navigate_and_load(app, state, desk, Route::Report { name: report_name });
        }
        WorkspaceNavigationTarget::Dashboard { dashboard_name } => {
            navigate_view_route(
                app,
                state,
                desk,
                Route::NamedDashboard {
                    name: dashboard_name,
                },
            );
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
    let has_env_password = env::var_os("KHITMEE_ERP_PASS")
        .or_else(|| env::var_os("KHITMEE_ERP_PASSWORD"))
        .is_some_and(|password| !password.to_string_lossy().trim().is_empty());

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
            } else if env_user.is_some() && has_env_password {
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
            } else if env_user.is_some() && has_env_password {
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
    if matches!(screen, 6 | 14) {
        if let Some(name) = configured_document_override() {
            state_ref.frappe_current_document = name.clone();
            desk_ref.active_document = name;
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
    if matches!(initial_route, Route::Form { .. } | Route::NewForm { .. }) {
        reset_form_view(app, &mut state_ref, &mut desk_ref);
    }
    if !auto_login_pending && matches!(screen, 10..=14) {
        apply_route_context(&mut state_ref, &mut desk_ref, &initial_route);
        restore_route_context(app, &mut state_ref, &mut desk_ref, &initial_route);
    }

    (screen, auto_login_pending)
}

pub(crate) fn start_automatic_login(app: &AppWindow, desk: &Rc<RefCell<FullDeskControllers>>) {
    desk.borrow_mut().workspace.login.password = env::var("KHITMEE_ERP_PASS")
        .or_else(|_| env::var("KHITMEE_ERP_PASSWORD"))
        .unwrap_or_default();
    if start_login_async(app, desk, false).is_err() {
        app.set_startup_connecting(false);
        sync_login_to_ui(app, &desk.borrow());
        apply_router_route(app, &Route::Login, false, false);
    }
}

fn adjacent_document_name(
    client: &ErpClient,
    doctype: &str,
    current: &str,
    delta: isize,
    order_by: &str,
) -> Option<String> {
    let payload = client
        .document_list(doctype, &[], &[], 0, 100, order_by)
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

fn navigate_adjacent_document(app: &AppWindow, state: &PilotState, delta: isize) {
    let Some(client) = state.erp_client.clone() else { return };
    let doctype = active_frappe_doctype(state).to_owned();
    let current = state.frappe_current_document.clone();
    let order_by = if state.frappe_sort_field.is_empty() {
        "modified desc".to_owned()
    } else {
        format!("{} {}", state.frappe_sort_field, if state.frappe_sort_ascending { "asc" } else { "desc" })
    };
    spawn_desk_load(app, &state.desk_loads.form, move || {
        let target = adjacent_document_name(&client, &doctype, &current, delta, &order_by);
        (doctype, target)
    }, move |app, state, desk, (doctype, target)| {
        if let Some(name) = target {
            dispatch_navigation_target(app, state, desk, WorkspaceNavigationTarget::DocumentForm { doctype, name });
        } else {
            app.set_status_text(if delta < 0 { "No previous document" } else { "No next document" }.into());
        }
    });
}

pub fn bind_full_desk_callbacks(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    workspace_chart_filters::bind(app, state, desk);
    report_charts::bind(app, state, desk);
    desk_services::bind(app, state, desk);
    sidebar::bind(app, state, desk);
    desk_writes::bind_dashboard(app, state, desk);
    item_stock::bind(app, state, desk);
    item_opening::bind(app, state, desk);
    party_groups::bind_credit_prompt(app, state, desk);
    party_cards::bind(app, state, desk);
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
            let sections = app.get_frappe_form_sections();
            if let Some(section) = sections.iter().find(|section| section.key == key && section.collapsible) {
                state_ref.frappe_section_overrides.insert(
                    (app.get_frappe_doctype_title().to_string(), key.to_string()),
                    !section.collapsed,
                );
                repaint_frappe_form(&app, &mut state_ref);
            }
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
        move || navigate_adjacent_document(&app.unwrap(), &state.borrow(), -1)
    });
    app.on_frappe_next_document({
        let app = app.as_weak();
        let state = state.clone();
        move || navigate_adjacent_document(&app.unwrap(), &state.borrow(), 1)
    });
    app.on_frappe_head_action({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |action| {
            let app = app.unwrap();
            if action == "Add manually" {
                app.invoke_frappe_add_clicked();
            } else {
                page_head::action(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), action.as_str());
            }
        }
    });
    app.on_frappe_source_event({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |action, key, value| source_picker::event(
            &app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(),
            action.as_str(), key.as_str(), value.as_str(),
        )
    });
    app.on_frappe_form_source_picked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |doctype, name, quantity| page_head::item_source(
            &app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(), doctype.as_str(), name.as_str(), quantity.as_str(),
        )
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
            if payment_reconciliation::invoke(&app, &mut state_ref, &mut desk_ref, action.as_str()) {
                sync_write_dialogs_to_ui(&app, &desk_ref);
                return;
            }
            match action.as_str() {
                "Delete" => {
                    desk_ref.write.request_confirm(ConfirmActionKind::Delete, &doctype, &docname);
                    let title = state_ref.frappe_metadata.get(&doctype)
                        .and_then(|payload| frappe_root_meta(payload, &doctype))
                        .and_then(|meta| {
                            let field = meta["title_field"].as_str()?;
                            state_ref.frappe_current_document_payload.as_ref()?[field]
                                .as_str().filter(|title| !title.is_empty())
                        });
                    if let Some(title) = title {
                        desk_ref.write.state.confirm_dialog.message =
                            format!("Permanently delete {title} ({docname})?");
                    }
                }
                "Cancel" => desk_ref.write.request_confirm(ConfirmActionKind::Cancel, &doctype, &docname),
                "Amend" => desk_writes::amend_form(&app, &state_ref, &desk_ref),
                "Duplicate" => {
                    if let Some(document) = state_ref.frappe_current_document_payload.clone() {
                        let meta = state_ref.frappe_metadata.get(&doctype)
                            .and_then(|payload| frappe_root_meta(payload, &doctype));
                        let duplicate = desk_ref.write.prepare_duplicate_doc(&document, meta.as_ref());
                        desk_writes::open_new_form(&app, &mut state_ref, &mut desk_ref, doctype, Some(duplicate));
                    }
                }
                "Print" => {
                    if !docname.is_empty() {
                        navigate_view_route(&app, &mut state_ref, &mut desk_ref,
                            Route::Print { doctype, name: docname, format: String::new() });
                    }
                }
                "Reload" => desk_writes::reload_form(&app, &state_ref, &desk_ref),
                "Single Variant" | "Multiple Variants" | "Variant" if doctype == "Item" =>
                    item_variants::open(&app, &state_ref, &mut desk_ref, action.as_str()),
                "Show Variants" | "Item Variant Settings" | "Variant Details Report" if doctype == "Item" =>
                    item_variants::view(&app, &mut state_ref, &mut desk_ref, action.as_str()),
                "Link with Customer" | "Link with Supplier" =>
                    party_configuration::open(&app, &state_ref, &mut desk_ref, action.as_str()),
                "Copy to Clipboard" => {
                    if let Some(document) = &state_ref.frappe_current_document_payload {
                        app.invoke_copy_form_to_clipboard(document.to_string().into());
                        show_alert("Copied to clipboard", "green");
                    }
                }
                action => page_head::form_action(&app, &mut state_ref, &mut desk_ref, action),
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
                    let state_ref = state.borrow();
                    let mut desk_ref = desk.borrow_mut();
                    run_report_async(&app, &state_ref, &mut desk_ref, false);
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
            attachments::reset_panel(&app);
            let mut desk_ref = desk.borrow_mut();
            desk_ref.login_generation.bump();
        desk_ref.view_generation.bump();
            desk_ref.workspace_generation.bump();
            desk_ref.workspace_request = None;
            desk_ref.pending_workspace_cards = None;
            desk_ref.write.state.quick_entry.close();
            desk_ref.write.state.confirm_dialog.close();
            if let Err(error) = crate::app_state::delete_stored_session(desk_ref.session_store.as_ref()) {
                app.set_status_text(error.into());
            }
            if let Some(client) = desk_ref.workspace.client() {
                super::route_cache::forget_boot(client);
            }
            let _ = desk_ref.workspace.logout();
            desk_ref.sidebar_pending = false;
            desk_ref.sidebar_generation.bump();
            desk_ref.sidebar.install(None, &Default::default());
            sync_login_to_ui(&app, &desk_ref);
            sync_awesomebar_to_ui(&app, &desk_ref);
            sync_write_dialogs_to_ui(&app, &desk_ref);
            let mut state_ref = state.borrow_mut();
            clear_counter_session(&app, &mut state_ref);
            state_ref.erp_client = None;
            clear_route_cache(&mut state_ref);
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
                    navigate_route(&app, &mut state_ref, &mut desk_ref, Route::Report { name: report_name.clone() });
                    open_report_async(&app, &state_ref, &mut desk_ref, report_name, ReportEntry::Query, filters);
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
                        let mut filters = parse_route_filters(doctype, &card.filters_json)?;
                        for row in &mut filters {
                            if matches!(row[2].as_str(), Some("in" | "not in")) {
                                if let Some(choices) = row[3].as_array_mut() {
                                    choices.retain(|choice| !choice.is_null());
                                }
                            }
                        }
                        Some(filters)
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
        move |chart_name, open_source| {
            use khitmee_erp::workspace::WorkspaceChartSource;
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if !open_source {
                dispatch_navigation_target(&app, &mut state_ref, &mut desk_ref,
                    WorkspaceNavigationTarget::Dashboard { dashboard_name: chart_name.to_string() });
                return;
            }
            match desk_ref.workspace.chart_source(chart_name.as_str()) {
                Some(WorkspaceChartSource::List { doctype }) => {
                    navigate_and_load(&app, &mut state_ref, &mut desk_ref, Route::List { doctype });
                }
                Some(WorkspaceChartSource::Report { name, filters }) => {
                    navigate_route(&app, &mut state_ref, &mut desk_ref, Route::Report { name: name.clone() });
                    open_report_async(&app, &state_ref, &mut desk_ref, &name, ReportEntry::WorkspaceChart, filters);
                }
                None => (),
            }
        }
    });
    app.on_frappe_select_row({
        let weak = app.as_weak();
        let state = state.clone();
        move |name| {
            if let Some(app) = weak.upgrade() {
                super::list::toggle_list_selection(&app, &mut state.borrow_mut(), Some(name.as_str()));
            }
        }
    });
    app.on_frappe_select_all_rows({
        let weak = app.as_weak();
        let state = state.clone();
        move || {
            if let Some(app) = weak.upgrade() {
                super::list::toggle_list_selection(&app, &mut state.borrow_mut(), None);
            }
        }
    });
    app.on_frappe_filter_by_cell({
        let weak = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |field, value| {
            let Some(app) = weak.upgrade() else { return };
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            let overrides = state.frappe_list_route_filters.as_ref().or(state.frappe_list_saved_filters.as_ref());
            let mut filters = overrides.cloned().unwrap_or_else(|| {
                state.frappe_metadata.get(&doctype)
                    .and_then(|metadata| super::boot::frappe_root_meta_ref(metadata, &doctype))
                    .map(super::list::frappe_parse_list_js)
                    .into_iter()
                    .flat_map(|config| config.filters)
                    .map(|(key, operator, value)| serde_json::json!([doctype, key, operator, value]))
                    .collect()
            });
            filters.retain(|row| row[0].as_str() != Some(doctype.as_str()) || row[1].as_str() != Some(field.as_str()));
            filters.push(serde_json::json!([doctype, field.as_str(), "=", value.as_str()]));
            state.frappe_filters.remove(field.as_str());
            apply_list_route_filters(&mut state, &mut desk.borrow_mut(), filters);
            state.frappe_limit = state.frappe_page_size;
            app.set_frappe_list_scroll_y(0.0);
            refresh_frappe_list(&app, &mut state);
        }
    });
    app.on_frappe_group_editor_search({
        let weak = app.as_weak();
        move |search| {
            let Some(app) = weak.upgrade() else { return };
            let choices = app.get_frappe_group_editor_choices();
            let needle = search.trim().to_lowercase();
            let matches = if needle.is_empty() {
                choices
            } else {
                slint_model(choices.iter().filter(|field| field.label.to_lowercase().contains(&needle)).collect())
            };
            app.set_frappe_group_editor_matches(matches);
        }
    });
    app.on_frappe_group_editor_toggle({
        let weak = app.as_weak();
        move |key, checked| {
            let Some(app) = weak.upgrade() else { return };
            let choices = app.get_frappe_group_editor_choices();
            let matches = app.get_frappe_group_editor_matches();
            for model in [choices, matches] {
                if let Some((index, mut field)) = model.iter().enumerate().find(|(_, field)| field.key == key) {
                    if field.checked != checked {
                        field.checked = checked;
                        model.set_row_data(index, field);
                    }
                }
            }
        }
    });
    app.on_frappe_group_editor_save({
        let weak = app.as_weak();
        let state = state.clone();
        move || {
            if let Some(app) = weak.upgrade() {
                super::list::save_group_fields(&app, &state.borrow());
            }
        }
    });

    app.on_frappe_group_opened({
        let weak = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |field| {
            let Some(app) = weak.upgrade() else { return };
            let request = {
                let state = state.borrow();
                let doctype = active_frappe_doctype(&state).to_owned();
                let Some(client) = state.erp_client.clone() else { return };
                let Some(group) = app.get_frappe_group_fields().iter().find(|group| group.key == field) else { return };
                let Some(metadata) = state.frappe_metadata.get(&doctype) else { return };
                let Some(meta) = super::boot::frappe_root_meta_ref(metadata, &doctype) else { return };
                let list_js = super::list::frappe_parse_list_js(metadata);
                let (filters, _) = super::list::list_query_filters(
                    &doctype,
                    meta,
                    &list_js,
                    state.frappe_list_route_filters.as_ref().or(state.frappe_list_saved_filters.as_ref()),
                    &state.frappe_filters,
                );
                let current_user = desk.borrow().workspace.login.logged_user.clone()
                    .unwrap_or_else(|| client.username().to_owned());
                (
                    client,
                    doctype,
                    group.key.to_string(),
                    group.fieldtype.to_string(),
                    filters,
                    current_user,
                    state.desk_loads.group_by.clone(),
                )
            };
            let (client, doctype, field_key, fieldtype, filters, current_user, generation) = request;
            app.set_frappe_group_source_options(slint_model(Vec::new()));
            app.set_frappe_open_group_field(field_key.as_str().into());
            app.set_frappe_group_options(slint_model(Vec::new()));
            app.set_frappe_group_options_loading(true);
            let apply_key = field_key.clone();
            spawn_desk_load(&app, &generation, move || {
                super::list::load_group_by_options(&client, &doctype, &field_key, &fieldtype, &filters, &current_user)
            }, move |app, _, _, result| {
                if app.get_frappe_open_group_field() != apply_key {
                    return;
                }
                let options = result.unwrap_or_default().into_iter().map(|option| crate::FrappeGroupByOption {
                    value: option.value.into(),
                    label: option.label.into(),
                    count: option.count.into(),
                    selected: option.selected,
                }).collect::<Vec<_>>();
                let options = slint_model(options);
                app.set_frappe_group_options(options.clone());
                app.set_frappe_group_source_options(options);
                app.set_frappe_group_options_loading(false);
            });
        }
    });

    app.on_frappe_group_search_edited({
        let weak = app.as_weak();
        move |text| {
            let Some(app) = weak.upgrade() else { return };
            let options = app.get_frappe_group_source_options();
            let search = text.trim().to_lowercase();
            let visible = if search.is_empty() {
                options
            } else {
                slint_model(options.iter().filter(|option| {
                    option.label.to_lowercase().contains(&search)
                        || option.value.to_lowercase().contains(&search)
                }).collect())
            };
            app.set_frappe_group_options(visible);
        }
    });

    app.on_frappe_group_option_selected({
        let weak = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |field, value| {
            let Some(app) = weak.upgrade() else { return };
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            let Some(metadata) = state.frappe_metadata.get(&doctype).cloned() else { return };
            let Some(meta) = super::boot::frappe_root_meta_ref(&metadata, &doctype).cloned() else { return };
            let list_js = super::list::frappe_parse_list_js(&metadata);
            let (mut filters, _) = super::list::list_query_filters(
                &doctype,
                &meta,
                &list_js,
                state.frappe_list_route_filters.as_ref().or(state.frappe_list_saved_filters.as_ref()),
                &state.frappe_filters,
            );
            let field_key = match field.as_str() {
                "assigned_to" => "_assign",
                "tags" => "_user_tags",
                other => other,
            };
            let selected = super::list::group_filter_value(&filters, field.as_str());
            filters.retain(|row| row[1].as_str() != Some(field_key));
            if field.as_str() == "tags" || selected.as_deref() != Some(value.as_str()) {
                filters.push(super::list::group_filter_row(&doctype, field.as_str(), value.as_str()));
            }
            state.frappe_filters.remove(field_key);
            state.frappe_filters.remove(field.as_str());
            apply_list_route_filters(&mut state, &mut desk.borrow_mut(), filters);
            state.frappe_limit = state.frappe_page_size;
            app.set_frappe_list_scroll_y(0.0);
            super::list::save_list_preferences(&app, &mut state, super::list::ListPreferenceChange::Filters);
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_list_visible_rows({
        let weak = app.as_weak();
        let state = state.clone();
        move |first, size| {
            let Some(app) = weak.upgrade() else { return };
            let window = (first.max(0) as usize, size.max(1) as usize);
            if let Ok(mut state) = state.try_borrow_mut() {
                update_list_window(&app, &mut state, window);
            } else {
                let _ = weak.upgrade_in_event_loop(move |app| {
                    with_desk_state(|state, _| update_list_window(&app, state, window));
                });
            }
        }
    });

    app.on_report_visible_rows({
        let weak = app.as_weak();
        let desk = desk.clone();
        move |first, size| {
            let Some(app) = weak.upgrade() else { return };
            let Ok(desk) = desk.try_borrow() else { return };
            let window = (first.max(0) as usize, size.max(1) as usize);
            if desk.report_window.replace(window) != window {
                let (rows, cells) = desk.report.project_body_window(window.0, window.1);
                apply_report_rows(&app, rows, cells);
            }
        }
    });

    // --- Shard 2: Reports ---
    app.on_report_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let state_ref = state.borrow();
            let mut desk_ref = desk.borrow_mut();
            run_report_async(&app, &state_ref, &mut desk_ref, true);
        }
    });
    app.on_report_run_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let state_ref = state.borrow();
            let mut desk_ref = desk.borrow_mut();
            run_report_async(&app, &state_ref, &mut desk_ref, true);
        }
    });
    app.on_report_clear_filters_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.clear_filters();
            apply_report_filters(&app, desk_ref.report.project_filters());
            app.set_report_error_message("".into());
            app.set_report_status_message(desk_ref.report.state().status_message.as_deref().unwrap_or_default().into());
            run_report_async(&app, &state.borrow(), &mut desk_ref, true);
        }
    });
    app.on_report_builder_page_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |size| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if desk.report.prepare_builder_page(size.max(0) as usize) {
                if let Some((_, ascending, _)) = desk.report.builder_page() {
                    app.set_report_builder_ascending(ascending);
                }
                run_report_async(&app, &state.borrow(), &mut desk, false);
            }
        }
    });
    app.on_report_builder_load_more({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let mut desk = desk.borrow_mut();
            if let Some(next) = desk.report.for_builder_next_page() {
                run_report_page_async(&app.unwrap(), &state.borrow(), &mut desk, next, false);
            }
        }
    });
    app.on_report_builder_group_chosen({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |field, function, number| {
            let mut desk = desk.borrow_mut();
            let app = app.unwrap();
            if desk.report.set_builder_group(field, function, number) {
                run_report_async(&app, &state.borrow(), &mut desk, false);
            } else if let Some(message) = &desk.report.state().error_message {
                app.set_report_error_message(message.as_str().into());
            }
        }
    });
    app.on_report_filter_edited({
        let desk = desk.clone();
        move |key, val| {
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.set_filter_value(key.as_str(), val.to_string());
        }
    });
    app.on_report_filter_accepted({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let state_ref = state.borrow();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.set_filter_value(key.as_str(), val.to_string());
            apply_report_filters(&app, desk_ref.report.project_filters());
            run_report_async(&app, &state_ref, &mut desk_ref, true);
        }
    });
    app.on_report_filter_toggled({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, checked| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            desk_ref.report.toggle_filter_check(key.as_str(), checked);
            apply_report_filters(&app, desk_ref.report.project_filters());
            run_report_async(&app, &state.borrow(), &mut desk_ref, true);
        }
    });
    app.on_report_filter_select_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key| {
            let app = app.unwrap();
            let state = state.borrow();
            let desk = desk.borrow();
            app.set_report_filter_choice_key(key.clone());
            app.set_report_filter_choices(slint_model(Vec::new()));
            let Some((target, query, filters)) = desk.report.filter_link_search(key.as_str()) else { return };
            let Some(client) = state.erp_client.clone() else { return };
            let reference = desk.report.state().ref_doctype.clone();
            spawn_desk_background(
                &app, &state.desk_loads.report_filter_search,
                move || client.search_link(&target, &query, Some(&reference), filters.as_ref(), 20).unwrap_or_default(),
                move |app, _, _, options| {
                    if app.get_report_filter_choice_key() == key {
                        app.set_report_filter_choices(slint_model(options.into_iter().map(|option| option.value.into()).collect()));
                    }
                },
            );
        }
    });
    app.on_report_filter_link_chosen({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, value| {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            desk.report.choose_filter_link(key.as_str(), value.as_str());
            apply_report_filters(&app, desk.report.project_filters());
            run_report_async(&app, &state.borrow(), &mut desk, true);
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
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if !desk.report.excel_uses_local_rows() {
                let Some(export) = desk.report.query_excel_export() else {
                    show_alert("No data to export", "red");
                    return;
                };
                let Some(client) = active_client(&mut state.borrow_mut(), &desk) else { return; };
                spawn_erp(app.as_weak(), move || export.execute(&client, &crate::frappe_report::export::default_export_dir()),
                    |_, result| match result {
                        Ok(path) => show_alert(format!("Saved to {}", path.display()), "green"),
                        Err(error) => show_alert(error, "red"),
                    },
                );
            } else {
                let result = desk.report.export_current(ExportFormat::ExcelTsv, None);
                desk_writes::show_export_outcome(result);
                sync_report_to_ui(&app, &desk);
            }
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
    desk_writes::bind_grid(app, state, desk);
    unreconcile::bind(app);
    update_items::bind(app, state, desk);
    app.on_frappe_link_search({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, label, target, query| {
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if let Some(client) = active_client(&mut state, &desk) {
                desk_writes::start_link_search(&app.unwrap(), &mut desk, client,
                    key.as_str(), label.as_str(), target.as_str(), query.as_str(), &state, None);
            }
        }
    });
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
                let grid_cell = desk_ref.write.state.link_popup.grid_cell.clone();
                desk_writes::start_link_search(
                    &app, &mut desk_ref, client,
                    &field_key,
                    &field_label,
                    &target_dt,
                    query.as_str(),
                    &state_ref,
                    grid_cell,
                );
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
            let target = desk_ref.write.state.link_popup.target_doctype.clone();
            let grid_cell = desk_ref.write.state.link_popup.grid_cell.clone();
            if let Some((key, chosen)) = desk_ref.write.select_link_option(value.as_str()) {
                if app.get_item_stock_dialog_open() && key == item_stock::TARGET {
                    item_stock::select_target(&app, chosen.into());
                } else if desk_ref.source_picker.is_some() {
                    source_picker::event(&app, &mut state.borrow_mut(), &mut desk_ref, "choose-link", &key, &chosen);
                } else if desk_ref.procurement_dialog.is_some() {
                    procurement::event(&app, &mut state.borrow_mut(), &mut desk_ref, "choose", &key, &chosen);
                } else if app.get_request_transit_open() && key == "in_transit_warehouse" {
                    page_head::request_transit_event(&app, &mut state.borrow_mut(), &mut desk_ref, "choose", &chosen);
                } else if desk_ref.update_items.is_some() {
                    update_items::edit(
                        &app,
                        &state.borrow(),
                        &mut desk_ref,
                        &key,
                        &chosen,
                        update_items::EditOrigin::LinkPicker,
                    );
                } else if let Some(cell) = grid_cell {
                    desk_writes::choose_grid_link(&app, &mut state.borrow_mut(), &mut desk_ref, &cell, &key, &chosen);
                } else if desk_ref.write.state.child_row_modal.open {
                    let mut state = state.borrow_mut();
                    desk_writes::choose_child_link(&app, &mut state, &mut desk_ref, &key, &chosen);
                } else if desk_ref.write.state.quick_entry.doctype == stock_selector::TITLE
                    && (key == "warehouse" || key.starts_with("entry_"))
                {
                    stock_selector::action(&app, &state.borrow(), &mut desk_ref, &key);
                } else if stock_entry_actions::link_selected(&app, &state.borrow(), &mut desk_ref, &key, &chosen) {
                } else if item_variants::is_attribute_search(&desk_ref, &key, &target) {
                    item_variants::edited(&mut desk_ref);
                } else if !desk_ref.write.state.quick_entry.open {
                    desk_writes::choose_form_link(&app, &state.borrow(), &desk_ref, key, target, chosen);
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
    app.on_request_transit_event({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |action, value| page_head::request_transit_event(&app.unwrap(), &mut state.borrow_mut(),
            &mut desk.borrow_mut(), action.as_str(), value.as_str())
    });
    app.on_procurement_event({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |action, key, value| procurement::event(&app.unwrap(), &mut state.borrow_mut(),
            &mut desk.borrow_mut(), action.as_str(), key.as_str(), value.as_str())
    });
    app.on_created_order_picked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let doctype = app.get_created_order_doctype();
            if !doctype.is_empty() && app.get_created_order_names().iter().any(|order| order == name) {
                app.set_frappe_message_open(false);
                navigate_and_load(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(),
                    Route::Form { doctype: doctype.to_string(), name: name.to_string() });
            }
        }
    });
    app.on_link_popup_create_requested({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            let popup = &desk.write.state.link_popup;
            if popup.open && frappe_boot_user_can(state.frappe_boot.as_ref(), "can_create", "Quality Inspection") {
                if let Some(draft) = stock_production::quality_link_seed(&state, &desk) {
                    desk_writes::open_new_form(&app, &mut state, &mut desk, "Quality Inspection".into(), Some(draft));
                    return;
                }
            }
            if !popup.open || desk.write.state.quick_entry.open
                || desk.write.state.child_row_modal.open
                || popup.grid_cell.is_some()
                || !frappe_boot_user_can(state.frappe_boot.as_ref(), "can_create", &popup.target_doctype)
            {
                return;
            }
            let doctype = popup.target_doctype.clone();
            let field = popup.field_key.clone();
            desk.write.dismiss_link_popup();
            sync_write_dialogs_to_ui(&app, &desk);
            desk_writes::open_entry(&app, &mut state, &mut desk, doctype, Some(field));
        }
    });
    app.on_quick_entry_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, val| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.write.state.quick_entry.busy {
                return;
            }
            item_variants::edit(&mut desk_ref, key.as_str(), val.as_str());
            stock_selector::edited(&mut desk_ref.write.state.quick_entry, key.as_str());
            if desk_ref.write.state.quick_entry.doctype == stock_selector::TITLE && key == "based_on" {
                stock_selector::action(&app, &state.borrow(), &mut desk_ref, key.as_str());
            }
            if item_variants::is_attribute_search(&desk_ref, key.as_str(), "Item Attribute Value") {
                let state_ref = state.borrow();
                if let Some(client) = state_ref.erp_client.clone() {
                    desk_writes::start_link_search(&app, &mut desk_ref, client, key.as_str(),
                        key.as_str(), "Item Attribute Value", val.as_str(), &state_ref, None);
                }
            }
            party_items::edited(&mut desk_ref, key.as_str());
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_quick_entry_field_focus_gained({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key| {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.write.state.quick_entry.busy
                || !item_variants::is_attribute_search(&desk_ref, key.as_str(), "Item Attribute Value")
            {
                return;
            }
            item_variants::edit(&mut desk_ref, key.as_str(), "");
            let state_ref = state.borrow();
            if let Some(client) = state_ref.erp_client.clone() {
                desk_writes::start_link_search(&app, &mut desk_ref, client, key.as_str(),
                    key.as_str(), "Item Attribute Value", "", &state_ref, None);
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_stock_selector_field_committed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key| stock_selector::action(&app.unwrap(), &state.borrow(), &mut desk.borrow_mut(), key.as_str())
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
                let label = desk_ref.write.state.quick_entry.fields.iter()
                    .find(|field| field.key == key.as_str()).map_or_else(|| key.to_string(), |field| field.label.clone());
                desk_writes::start_link_search(
                    &app, &mut desk_ref, client,
                    key.as_str(),
                    &label,
                    target_dt.as_str(),
                    "",
                    &state_ref,
                    None,
                );
            }
        }
    });
    app.on_quick_entry_save_clicked({
        let app = app.as_weak();
        let desk = desk.clone();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut desk = desk.borrow_mut();
            if payment_reconciliation::submit(&app, &mut state.borrow_mut(), &mut desk) {
                return;
            }
            if stock_production::submit(&app, &mut state.borrow_mut(), &mut desk) {
                return;
            }
            if stock_entry_actions::submit(&app, &state.borrow(), &mut desk) {
                return;
            }
            if stock_manufacturing::submit(&app, &mut state.borrow_mut(), &mut desk) {
                return;
            }
            if journal_actions::submit(&app, &mut state.borrow_mut(), &mut desk) {
                return;
            }
            if item_variants::submit(&app, &mut state.borrow_mut(), &mut desk) {
                return;
            }
            if party_items::submit(&app, &state.borrow(), &mut desk) {
                return;
            }
            if party_configuration::submit(&app, &state.borrow(), &mut desk) {
                return;
            }
            if desk.write.state.quick_entry.doctype == stock_selector::TITLE {
                stock_selector::submit(&app, &state.borrow(), &mut desk, false);
            } else if app.get_payment_outstanding_action().is_empty() {
                desk_writes::start_quick_entry(&app, &mut desk);
            } else {
                payment_outstanding::submit(&app, &mut state.borrow_mut(), &mut desk);
            }
        }
    });
    app.on_quick_entry_edit_full_form_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if stock_production::auto_assign(&app, &mut desk_ref) {
                return;
            }
            if desk_ref.write.state.quick_entry.doctype == stock_selector::TITLE {
                stock_selector::edit_full_form(&app, &mut state_ref, &mut desk_ref);
            } else if let Some(draft) = desk_ref.write.promote_quick_entry_to_full_form() {
                let doctype = draft["doctype"].as_str().unwrap_or_default().to_owned();
                sync_write_dialogs_to_ui(&app, &desk_ref);
                desk_writes::open_new_form(&app, &mut state_ref, &mut desk_ref, doctype, Some(draft));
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
            if desk_ref.item_variant_dialog.is_some() {
                desk_ref.write.dismiss_link_popup();
            }
            desk_ref.item_variant_dialog = None;
            desk_ref.party_link_role = None;
            app.set_payment_outstanding_action("".into());
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_closed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            let mut state = state.borrow_mut();
            if let Some(cell) = desk_ref.uncommitted_tax_account.take() {
                if let Some(account) = state.frappe_current_document_payload.as_ref()
                    .and_then(|doc| cell.row(doc))
                    .and_then(|row| row["account_head"].as_str())
                    .filter(|account| !account.is_empty())
                {
                    desk_ref.pending_tax_accounts.retain(|(pending, _)| pending != &cell);
                    desk_ref.pending_tax_accounts.push_back((cell, account.to_owned()));
                }
            }
            desk_ref.write.state.child_row_modal.close();
            flush_pending_tax_accounts(&app, &mut state, &mut desk_ref);
            if state.frappe_form_dirty {
                let name = state.frappe_current_document.clone();
                refresh_frappe_form(&app, &mut state, &name);
            }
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
            if let Some((_, field)) = reactive_modal_field(&state_ref, &desk_ref, key.as_str()) {
                let field = field.key.clone();
                if let Some(spec) = desk_ref.write.state.child_row_modal.fields.iter_mut().find(|spec| spec.key == field) {
                    spec.value = val.to_string();
                }
                return;
            }
            let modal = &desk_ref.write.state.child_row_modal;
            let was_inclusive = state_ref.frappe_current_document_payload.as_ref().is_some_and(|doc| {
                khitmee_erp::write_path::value_is_truthy(doc["taxes"][modal.row_index].get("included_in_print_rate"))
            });
            let variant_setting = state_ref.frappe_current_document_payload.as_ref().is_some_and(|doc| {
                doc["doctype"] == "Item Variant Settings"
                    && desk_ref.write.state.child_row_modal.table_fieldname == "fields" && key == "field_name"
            });
            let mapped_value = variant_setting.then(|| item_variants::variant_settings_option_value(val.as_str()));
            let value = mapped_value.as_deref().unwrap_or(val.as_str());
            let updated = state_ref.frappe_current_document_payload.as_mut().is_some_and(|doc|
                desk_ref.write.edit_child_row_field(doc, key.as_str(), value));
            if updated {
                state_ref.frappe_form_dirty = true;
            }
            let modal = &desk_ref.write.state.child_row_modal;
            if desk_writes::is_tax_account_edit(&modal.table_fieldname, key.as_str()) {
                let index = modal.row_index;
                let name = state_ref.frappe_current_document_payload.as_ref()
                    .and_then(|doc| doc["taxes"].get(index))
                    .and_then(|row| row["name"].as_str())
                    .map(str::to_owned);
                desk_ref.uncommitted_tax_account = Some(crate::frappe_write::state::GridLinkCell {
                    table: "taxes".to_owned(), index, name,
                    revision: crate::frappe_write::child_table::child_rows_revision(),
                });
            }
            let modal = &desk_ref.write.state.child_row_modal;
            if updated && modal.open && !modal.read_only && modal.table_fieldname == "taxes"
                && matches!(key.as_str(), "charge_type" | "included_in_print_rate")
            {
                let index = modal.row_index;
                if key == "included_in_print_rate" {
                    desk_writes::refresh_transaction_inclusive_tax(&app, &mut state_ref, index, was_inclusive);
                } else {
                    desk_writes::apply_tax_charge_type(&app, &mut state_ref, index);
                }
                let meta = desk_writes::grid_fields(&state_ref, "taxes").map(|(_, child)| child);
                if let Some(doc) = &state_ref.frappe_current_document_payload {
                    desk_ref.write.navigate_child_row_in_modal(doc, index, meta.as_ref());
                }
            } else if modal.table_fieldname == "items" && desk_writes::transaction_trigger_field(key.as_str()) {
                let index = modal.row_index;
                desk_writes::refresh_transaction_item_edit(&app, &mut state_ref, &mut desk_ref,
                    index, key.to_string());
            }
            if updated && desk_writes::tax_row_trigger_field(key.as_str()) {
                let index = desk_ref.write.state.child_row_modal.row_index;
                desk_writes::refresh_tax_modal_totals(&app, &mut state_ref, &mut desk_ref, Some(index));
                let stored = state_ref.frappe_current_document_payload.as_ref()
                    .and_then(|doc| doc["taxes"].get(index)).and_then(|row| row.get(key.as_str())).cloned();
                let typed = val.trim().parse::<f64>().unwrap_or(0.0);
                let unchanged = match &stored {
                    Some(serde_json::Value::Number(number)) => number.as_f64() == Some(typed),
                    Some(serde_json::Value::String(text)) => text == val.as_str(),
                    _ => val.trim().is_empty(),
                };
                if unchanged {
                    if let Some(field) = desk_ref.write.state.child_row_modal.fields.iter_mut()
                        .find(|field| field.key == key.as_str())
                    {
                        field.value = val.to_string();
                    }
                }
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_child_modal_field_accepted({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, value| {
            let mut desk = desk.borrow_mut();
            if matches!(key.as_str(), "add_serial_batch_bundle" | "pick_serial_and_batch" | "add_serial_batch_for_rejected_qty")
                && desk.write.state.child_row_modal.open
                && !desk.write.state.child_row_modal.read_only && desk.write.state.child_row_modal.table_fieldname == "items"
            {
                stock_selector::open(&app.unwrap(), &state.borrow(), &desk, desk.write.state.child_row_modal.row_index,
                    key == "add_serial_batch_for_rejected_qty");
                return;
            }
            let changed = reactive_modal_field(&state.borrow(), &desk, key.as_str())
                .map(|(previous, field)| {
                    let next = crate::frappe_write::state::coerce_field_json_value(&field.fieldtype, value.as_str());
                    match (previous.as_f64(), next.as_f64()) {
                        (Some(previous), Some(next)) => previous != next,
                        _ if previous.is_null() => !value.is_empty(),
                        _ => *previous != next,
                    }
                });
            if let Some(changed) = changed {
                if changed {
                    desk_writes::choose_child_link(&app.unwrap(), &mut state.borrow_mut(), &mut desk, key.as_str(), value.as_str());
                }
                return;
            }
            if desk_writes::is_tax_account_edit(&desk.write.state.child_row_modal.table_fieldname, key.as_str()) {
                desk_writes::choose_child_link(&app.unwrap(), &mut state.borrow_mut(), &mut desk, key.as_str(), value.as_str());
            }
        }
    });
    app.on_child_modal_field_committed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, value| {
            let mut desk = desk.borrow_mut();
            let changed = reactive_modal_field(&state.borrow(), &desk, key.as_str())
                .map(|(previous, field)| {
                    let next = crate::frappe_write::state::coerce_field_json_value(&field.fieldtype, value.as_str());
                    match (previous.as_f64(), next.as_f64()) {
                        (Some(previous), Some(next)) => previous != next,
                        _ if previous.is_null() => !value.is_empty(),
                        _ => *previous != next,
                    }
                });
            if let Some(changed) = changed {
                if changed {
                    desk_writes::choose_child_link(&app.unwrap(), &mut state.borrow_mut(), &mut desk, key.as_str(), value.as_str());
                }
                return;
            }
            let modal = &desk.write.state.child_row_modal;
            if desk_writes::is_tax_account_edit(&modal.table_fieldname, key.as_str())
                && desk.uncommitted_tax_account.as_ref().is_some_and(|cell| {
                    cell.index == modal.row_index
                        && state.borrow().frappe_current_document_payload.as_ref().is_some_and(|doc| cell.row(doc).is_some())
                })
            {
                desk_writes::choose_child_link(&app.unwrap(), &mut state.borrow_mut(), &mut desk, key.as_str(), value.as_str());
            }
        }
    });
    app.on_child_modal_link_search_requested({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, target| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            let modal = &desk.write.state.child_row_modal;
            let uom_lookup = app.get_item_uom_lookup_pending() && modal.table_fieldname == "uoms" && key == "uom";
            if !modal.open || modal.read_only || (app.get_frappe_form_busy() && !uom_lookup) {
                return;
            }
            let Some(field) = modal.fields.iter().find(|field| field.key == key.as_str()) else { return };
            let (label, query) = (field.label.clone(), field.value.clone());
            let target = if field.fieldtype == "Dynamic Link" {
                state.frappe_current_document_payload.as_ref()
                    .and_then(|doc| doc[&modal.table_fieldname][modal.row_index][&field.options].as_str())
                    .unwrap_or_default().to_owned()
            } else {
                target.to_string()
            };
            if let Some(client) = active_client(&mut state, &desk) {
                desk_writes::start_link_search(&app, &mut desk, client, key.as_str(),
                    &label, target.as_str(), &query, &state, None);
            }
        }
    });
    for duplicate in [false, true] {
        let weak = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        let add = move || {
            let app = weak.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            let meta = desk_writes::grid_fields(&state, &desk.write.state.child_row_modal.table_fieldname)
                .map(|(_, meta)| meta);
            let legacy_tracking = stock_entry::legacy_tracking_preferred(state.frappe_boot.as_ref());
            let PilotState { frappe_current_document_payload, desk_loads, .. } = &mut *state;
            if let Some(doc) = frappe_current_document_payload.as_mut() {
                let index = if duplicate { desk.write.duplicate_child_row_in_modal(doc, meta.as_ref()) }
                    else { desk.write.add_child_row_in_modal(doc, meta.as_ref()) };
                if let Some(index) = index {
                    let table = desk.write.state.child_row_modal.table_fieldname.clone();
                    material_request::initialize_row(doc, &table, index);
                    if doc["doctype"] == "Stock Entry" && table == "items" {
                        stock_entry::inherit_tracking_preference(&mut doc[table.as_str()][index], legacy_tracking);
                    }
                    if let Some(meta) = meta.as_ref() {
                        accounting_dimensions::copy_first_row(desk_loads.form_extras.as_ref(), doc, &table, index, meta);
                    }
                    desk.write.state.child_row_modal.fields =
                        crate::frappe_write::child_table::extract_child_row_fields(
                            doc,
                            &doc[table.as_str()][index],
                            meta.as_ref(),
                            desk.write.state.child_row_modal.perpetual_inventory,
                        );
                }
                desk_writes::refresh_grid(&app, &mut state);
            }
            sync_write_dialogs_to_ui(&app, &desk);
        };
        if duplicate { app.on_child_modal_duplicate_row_clicked(add); }
        else { app.on_child_modal_add_row_clicked(add); }
    }
    app.on_child_modal_delete_row_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            let table = desk_ref.write.state.child_row_modal.table_fieldname.clone();
            let meta = desk_writes::grid_fields(&state_ref, &table).map(|(_, meta)| meta);
            let deleted = state_ref.frappe_current_document_payload.as_mut().is_some_and(|doc|
                desk_ref.write.delete_child_row_in_modal(doc, meta.as_ref()));
            if deleted {
                desk_writes::refresh_revaluation_totals(&mut state_ref, &table);
                desk_writes::refresh_journal_totals(&mut state_ref, &table);
            }
            if deleted && !desk_writes::refresh_tax_modal_totals(&app, &mut state_ref, &mut desk_ref, None)
                && !desk_writes::refresh_shipping_after_item_removal(&app, &mut state_ref, &desk_ref, &table)
            {
                desk_writes::refresh_grid(&app, &mut state_ref);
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
            let meta = desk_writes::grid_fields(&state_ref, &desk_ref.write.state.child_row_modal.table_fieldname)
                .map(|(_, meta)| meta);
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref
                    .write
                    .move_child_row_in_modal(doc, -1, meta.as_ref());
                desk_writes::refresh_grid(&app, &mut state_ref);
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
            let meta = desk_writes::grid_fields(&state_ref, &desk_ref.write.state.child_row_modal.table_fieldname)
                .map(|(_, meta)| meta);
            if let Some(doc) = state_ref.frappe_current_document_payload.as_mut() {
                desk_ref
                    .write
                    .move_child_row_in_modal(doc, 1, meta.as_ref());
                desk_writes::refresh_grid(&app, &mut state_ref);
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
            let meta = desk_writes::grid_fields(&state_ref, &desk_ref.write.state.child_row_modal.table_fieldname)
                .map(|(_, meta)| meta);
            if let Some(doc) = state_ref.frappe_current_document_payload.as_ref() {
                let current = desk_ref.write.state.child_row_modal.row_index as i32;
                let total = desk_ref.write.state.child_row_modal.total_rows as i32;
                if total > 0 {
                    let target = (current + delta).clamp(0, total - 1) as usize;
                    desk_ref.write.navigate_child_row_in_modal(doc, target, meta.as_ref());
                }
            }
            sync_write_dialogs_to_ui(&app, &desk_ref);
        }
    });
    app.on_payment_schedule_toggled({
        let app = app.as_weak();
        let desk = desk.clone();
        move |key, checked| page_head::update_payment_schedule(&app.unwrap(), &mut desk.borrow_mut(), key.as_str(), checked)
    });
    app.on_payment_schedule_confirmed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || page_head::confirm_invoice_payment_schedules(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut())
    });
    app.on_payment_schedule_cancelled({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            desk.borrow_mut().payment_schedules.clear();
            app.unwrap().set_payment_schedule_dialog_open(false);
        }
    });
    app.on_delivery_date_toggled({
        let app = app.as_weak();
        move |key, checked| {
            let model = app.unwrap().get_delivery_date_fields();
            if let Some((index, mut field)) = model.iter().enumerate().find(|(_, field)| field.key == key) {
                field.checked = checked;
                model.set_row_data(index, field);
            }
        }
    });
    app.on_delivery_date_confirmed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || page_head::confirm_delivery_note(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut())
    });
    app.on_purchase_return_decided({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |rejected| {
            let app = app.unwrap();
            if app.get_purchase_return_prompt_open() {
                app.set_purchase_return_prompt_open(false);
                page_head::make_purchase_return(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), rejected);
            }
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
            if kind == ConfirmActionKind::Delete && party_items::remove(&app, &state, &mut desk) {
                return;
            }
            if kind == ConfirmActionKind::BundleQuantity {
                desk.write.state.confirm_dialog.close();
                sync_write_dialogs_to_ui(&app, &desk);
                stock_selector::submit(&app, &state, &mut desk, true);
                return;
            }
            let action = match kind {
                ConfirmActionKind::Delete => "Delete",
                ConfirmActionKind::Cancel => "Cancel",
                ConfirmActionKind::Submit => "Submit",
                ConfirmActionKind::Amend => "Amend",
                ConfirmActionKind::BundleQuantity => unreachable!(),
            };
            if kind == ConfirmActionKind::Submit {
                let doctype = active_frappe_doctype(&state).to_owned();
                if let Some(document) = state.frappe_current_document_payload.as_ref() {
                    let missing = crate::frappe_core::form::missing_mandatory_lines_for_open_form(&state, &doctype, document);
                    if !missing.is_empty() {
                        desk.write.state.confirm_dialog.close();
                        sync_write_dialogs_to_ui(&app, &desk);
                        crate::frappe_core::form::show_missing_fields_dialog(&app, &missing);
                        return;
                    }
                    if let Some(message) = before_save_validation_error(document) {
                        desk.write.state.confirm_dialog.close();
                        sync_write_dialogs_to_ui(&app, &desk);
                        app.set_frappe_message_title("Message".into());
                        app.set_frappe_message_text(message.into());
                        app.set_frappe_message_open(true);
                        return;
                    }
                }
            }
            let Some((client, _, _)) = saved_form_session(&app, &state, action) else {
                desk.write.state.confirm_dialog.close();
                sync_write_dialogs_to_ui(&app, &desk);
                return;
            };
            let current_doc = state.frappe_current_document_payload.clone();
            let mut write = desk.write.clone();
            write.state.confirm_dialog.kind = Some(kind);
            desk.write.state.confirm_dialog.busy = true;
            sync_write_dialogs_to_ui(&app, &desk);
            spawn_form_job(
                &app,
                &desk,
                move || {
                    let target = (write.state.confirm_dialog.doctype.clone(),
                        write.state.confirm_dialog.docname.clone());
                    let result = write.execute_confirmed_action(&client, current_doc.as_ref());
                    let committed = result.is_ok() && kind != ConfirmActionKind::Amend;
                    (result, committed.then_some(target))
                },
                move |app, state, desk, result| {
                    desk.write.state.confirm_dialog.close();
                    sync_write_dialogs_to_ui(app, desk);
                    match result {
                        Ok(ConfirmedActionOutcome::Submitted { doc }) => {
                            let name = state.frappe_current_document.clone();
                            state.frappe_form_dirty = false;
                            crate::frappe_core::form::clear_form_feedback(state);
                            crate::frappe_core::form::refresh_frappe_form_with_document(app, state, &name, Some(doc));
                            show_alert("Submitted", "green");
                        }
                        Ok(ConfirmedActionOutcome::Deleted { .. }) => {
                            navigate_frappe_browser(app, state, desk);
                            show_alert("Deleted", "green");
                        }
                        Ok(ConfirmedActionOutcome::Cancelled { name, doc, .. }) => {
                            state.frappe_form_dirty = false;
                            super::form::refresh_frappe_form_with_document(app, state, &name, doc);
                            super::form::set_form_feedback(app, state, "Cancelled");
                            show_alert("Cancelled", "green");
                        }
                        Ok(ConfirmedActionOutcome::Amended { doc }) => {
                            let doctype = active_frappe_doctype(state).to_owned();
                            desk_writes::open_new_form(app, state, desk, doctype, Some(doc));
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
            attachments::start(
                &app.unwrap(),
                &state.borrow(),
                &mut desk.borrow_mut(),
                attachments::Action::Upload { path: path.as_str().into(), is_private },
            );
        }
    });
    app.on_comment_panel_refresh_attachments({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            attachments::start(
                &app.unwrap(),
                &state.borrow(),
                &mut desk.borrow_mut(),
                attachments::Action::Refresh,
            );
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
            match view_str.as_str() {
                "Tree" => {
                    navigate_and_load(&app, &mut state_ref, &mut desk_ref, Route::Tree { doctype });
                    return;
                }
                "Image" | "Gantt" => {
                    show_alert(format!("{view_str} View is available in web Desk"), "orange");
                    return;
                }
                _ => {}
            }
            match mode {
                FrappeViewMode::List => {
                    desk_ref.views.active_view = FrappeViewMode::List;
                    desk_ref.views.active_doctype = doctype.clone();
                    sync_views_to_ui(&app, &desk_ref);
                    if matches!(desk_ref.router.current(), Route::Tree { .. }) {
                        open_filtered_list(&app, &mut state_ref, &mut desk_ref, &doctype, vec![]);
                    } else {
                        navigate_frappe_browser(&app, &mut state_ref, &mut desk_ref);
                    }
                }
                FrappeViewMode::Report => {
                    let route = Route::list_report(doctype);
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
    app.on_dashboard_menu_picked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if desk.views.dashboard.named_dashboard {
                let name = desk.views.dashboard.dashboard_name.clone();
                match index {
                    0 if !name.is_empty() => load_desk_route(
                        &app,
                        &mut state,
                        &mut desk,
                        Route::Form {
                            doctype: "Dashboard".into(),
                            name,
                        },
                        true,
                    ),
                    1 => load_desk_route(
                        &app,
                        &mut state,
                        &mut desk,
                        Route::NewForm {
                            doctype: "Dashboard".into(),
                        },
                        true,
                    ),
                    2 if !name.is_empty() => {
                        desk.views.dashboard.chart_choices.clear();
                        load_view_route(&app, &mut state, &mut desk, &Route::NamedDashboard { name });
                    }
                    _ => {}
                }
                return;
            }
            let doctype = desk.views.active_doctype.clone();
            match index {
                0 => open_filtered_list(&app, &mut state, &mut desk, "Dashboard Chart",
                    vec![serde_json::json!(["Dashboard Chart", "document_type", "=", doctype])]),
                1 => {
                    desk.views.dashboard.chart_choices.clear();
                    load_view_route(&app, &mut state, &mut desk, &Route::Dashboard { doctype });
                }
                2 => load_desk_route(&app, &mut state, &mut desk, Route::List { doctype }, true),
                3 => load_desk_route(&app, &mut state, &mut desk, Route::Form {
                    doctype: "DocType".into(),
                    name: doctype,
                }, true),
                4 => load_desk_route(&app, &mut state, &mut desk,
                    Route::List { doctype: "User Permission".into() }, true),
                5 => load_desk_route(&app, &mut state, &mut desk,
                    Route::List { doctype: "Custom DocPerm".into() }, true),
                _ => {}
            }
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
    app.on_view_error_closed({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let mut desk = desk.borrow_mut();
            desk.views.error_dialog.clear();
            desk.views.kanban.move_error.clear();
            sync_views_to_ui(&app.unwrap(), &desk);
        }
    });
    let kanban_midpoints = Rc::new(RefCell::new(std::collections::HashMap::new()));
    app.on_kanban_card_positioned({
        let midpoints = kanban_midpoints.clone();
        move |column, card, midpoint| {
            midpoints.borrow_mut().insert((column as usize, card as usize), midpoint);
        }
    });
    app.on_kanban_card_moved({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name, from_col, to_col, y| {
            let app = app.unwrap();
            let mut state_ref = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            if desk_ref.views.kanban.loading {
                return;
            }
            let slot = {
                let midpoints = kanban_midpoints.borrow();
                desk_ref.views.kanban.columns.iter().enumerate()
                    .find(|(_, lane)| lane.name == to_col.as_str())
                    .map_or(0, |(index, lane)| lane.cards.iter().enumerate()
                        .filter(|(_, card)| card.name != name.as_str())
                        .take_while(|(card, _)| midpoints.get(&(index, *card)).is_some_and(|midpoint| y >= *midpoint))
                        .count())
            };
            queue_view_work(&app, &mut state_ref, &mut desk_ref, move |views, client| {
                let _ = views.move_kanban_card(Some(client), name.as_str(), from_col.as_str(), to_col.as_str(), slot);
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
    app.on_calendar_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |doctype| {
            let route = Route::Calendar { doctype: doctype.to_string() };
            navigate_view_route(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(), route);
        }
    });
    app.on_calendar_sort_direction_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let mut desk = desk.borrow_mut();
            desk.views.calendar.sort_descending = !desk.views.calendar.sort_descending;
            queue_view_work(&app.unwrap(), &mut state.borrow_mut(), &mut desk, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_sort_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |index| {
            let Some(field) = ["modified", "creation", "name"].get(index as usize) else { return };
            let mut desk = desk.borrow_mut();
            let calendar = &mut desk.views.calendar;
            calendar.sort_field = (*field).to_owned();
            queue_view_work(&app.unwrap(), &mut state.borrow_mut(), &mut desk, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
        }
    });
    app.on_calendar_filter_changed({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |value| {
            let mut desk = desk.borrow_mut();
            let calendar = &mut desk.views.calendar;
            calendar.filters.clear();
            if !value.trim().is_empty() {
                calendar.filters.push(serde_json::json!([calendar.doctype, "name", "like", format!("%{}%", value.trim())]));
            }
            queue_view_work(&app.unwrap(), &mut state.borrow_mut(), &mut desk, |views, client| {
                let _ = views.calendar.load_from_erp(client);
            });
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
    desk_print::bind(app, state, desk);
}

mod workspace_chart_filters;
#[cfg(test)]
#[path = "desktop_test_support.rs"]
mod desktop_test_support;
mod report_charts;
#[cfg(test)]
#[path = "report_filter_tests.rs"]
mod report_filter_tests;
#[cfg(test)]
#[path = "report_group_tests.rs"]
mod report_group_tests;
#[cfg(test)]
#[path = "form_actions_tests.rs"]
mod form_actions_tests;

#[cfg(test)]
#[path = "form_layout_tests.rs"]
mod form_layout_tests;

#[cfg(test)]
#[path = "tax_rows_tests.rs"]
mod tax_rows_tests;
#[cfg(test)]
#[path = "transaction_tax_edit_tests.rs"]
mod transaction_tax_edit_tests;
#[cfg(test)]
#[path = "list_open_tests.rs"]
mod list_open_tests;

#[cfg(test)]
#[path = "transaction_item_tax_tests.rs"]
mod transaction_item_tax_tests;

#[cfg(test)]
#[path = "list_group_tests.rs"]
mod list_group_tests;
#[cfg(test)]
#[path = "workspace_chart_tests.rs"]
mod workspace_chart_tests;
#[cfg(test)]
#[path = "kanban_move_tests.rs"]
mod kanban_move_tests;
#[cfg(test)]
#[path = "../app_state/session_tests.rs"]
mod session_tests;
#[cfg(test)]
#[path = "../app_state/routes_tests.rs"]
mod routes_tests;

#[cfg(test)]
#[path = "tax_charge_tests.rs"]
mod tax_charge_tests;

#[cfg(test)]
#[path = "visual_parity_240_tests.rs"]
mod visual_parity_240_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn test_desk(route: Route) -> FullDeskControllers {
        let store = crate::app_state::session_store(std::path::Path::new("test-state.json"), true);
        let mut desk = FullDeskControllers::new("http://127.0.0.1", store);
        desk.router = Router::new(route);
        desk.form_draft.open();
        desk
    }

    #[test]
    fn late_save_cannot_finish_another_new_draft_at_the_same_route() {
        let mut desk = test_desk(Route::NewForm { doctype: "Item".into() });
        let screen = desk.router.current().screen_id();
        let first_draft = FormView::capture(&desk, screen);
        assert!(desk.form_draft.begin_operation());

        desk.router.navigate(Route::List { doctype: "Item".into() });
        desk.view_generation.bump();
        desk.router.navigate(first_draft.route.clone());
        desk.view_generation.bump();
        desk.form_draft.open();
        let second_draft = FormView::capture(&desk, screen);
        assert!(desk.form_draft.begin_operation());

        // The two New Form routes are equal, but A's reply cannot finish B's save.
        assert_eq!(desk.router.current(), &first_draft.route);
        assert!(!first_draft.finish_operation(&desk, screen, || {}));
        assert!(desk.form_draft.pending.get());
        assert!(second_draft.finish_operation(&desk, screen, || {}));
    }

    #[test]
    fn reopening_the_same_new_form_also_replaces_the_draft_identity() {
        let mut desk = test_desk(Route::NewForm { doctype: "Item".into() });
        let screen = desk.router.current().screen_id();
        let first_draft = FormView::capture(&desk, screen);
        assert!(desk.form_draft.begin_operation());

        desk.form_draft.open();
        assert!(desk.view_generation.is_current(first_draft.generation));
        assert!(desk.form_draft.begin_operation());
        assert!(!first_draft.finish_operation(&desk, screen, || {}));
        assert!(desk.form_draft.pending.get());
    }

    #[test]
    fn navigating_away_and_back_rejects_the_previous_form_completion() {
        let mut desk = test_desk(Route::Form { doctype: "Item".into(), name: "ITEM-1".into() });
        let screen = desk.router.current().screen_id();
        let previous_view = FormView::capture(&desk, screen);
        assert!(desk.form_draft.begin_operation());

        desk.router.navigate(Route::List { doctype: "Item".into() });
        desk.view_generation.bump();
        desk.router.back();
        desk.view_generation.bump();
        // Even if the draft is retained, returning via history starts a new view.
        assert_eq!(desk.router.current(), &previous_view.route);
        assert_eq!(desk.form_draft.id, previous_view.draft);
        assert!(!previous_view.finish_operation(&desk, screen, || {}));
    }

    #[test]
    fn confirmed_save_after_leaving_expires_the_cached_document() {
        let mut desk = test_desk(Route::Form { doctype: "Item".into(), name: "ITEM-1".into() });
        let mut state = PilotState::default();
        state.frappe_current_document_payload =
            Some(serde_json::json!({"doctype": "Item", "name": "ITEM-1", "description": "Old"}));
        state.desk_loads.form_loaded = Some(("Item".into(), "ITEM-1".into(), std::time::Instant::now()));
        state.desk_loads.report_columns.push_back((desk.router.current().clone(), vec![]));
        let read_revision = state.desk_loads.write_revision;
        assert!(super::super::form::form_is_fresh(&state, "Item", "ITEM-1"));

        let saved_view = FormView::capture(&desk, desk.router.current().screen_id());
        assert!(desk.form_draft.begin_operation());
        desk.router.navigate(Route::List { doctype: "Item".into() });
        desk.view_generation.bump();
        desk.form_draft.open();

        let current_screen = desk.router.current().screen_id();
        assert!(!saved_view.finish_operation(&desk, current_screen, || state.desk_loads.invalidate_write()));
        assert!(matches!(desk.router.current(), Route::List { .. }));
        assert!(state.desk_loads.report_columns.is_empty());
        assert_ne!(read_revision, state.desk_loads.write_revision);
        // The normal return path will fetch the saved document from ERP.
        desk.router.back();
        assert!(!super::super::form::form_is_fresh(&state, "Item", "ITEM-1"));
    }

    #[test]
    fn duplicate_save_is_rejected_while_the_current_draft_is_pending() {
        let desk = test_desk(Route::NewForm { doctype: "Item".into() });
        let screen = desk.router.current().screen_id();
        let saved_view = FormView::capture(&desk, screen);
        assert!(desk.form_draft.begin_operation());
        assert!(!desk.form_draft.begin_operation());
        assert!(saved_view.finish_operation(&desk, screen, || {}));
        assert!(desk.form_draft.begin_operation());
    }

    #[test]
    fn write_from_an_ended_session_cannot_invalidate_the_active_cache() {
        let desk = test_desk(Route::NewForm { doctype: "Item".into() });
        let screen = desk.router.current().screen_id();
        let previous_session = FormView::capture(&desk, screen);
        desk.login_generation.bump();
        assert!(!previous_session.finish_operation(&desk, screen, || {
            panic!("an earlier login cannot invalidate this session's cache");
        }));
    }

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
    fn report_pie_and_donut_sum_values_across_datasets() {
        use slint::Model;
        let mut report = ReportController::new("USD");
        for kind in ["pie", "donut"] {
            report.apply_report_result(khitmee_erp::report::parse_query_report_response(
                "Revenue", &serde_json::json!({
                    "result": [["East", 2]],
                    "chart": {"type": kind, "data": {"labels": ["East", "West", "South"], "datasets": [
                        {"values": [2, 8, -3]}, {"values": [4, -4, 1]}, {"values": [3, 2]}
                    ]}}
                }),
            ));
            let plot = report.chart_plot();
            assert_eq!(plot.samples.row_count(), 2);
            let east = plot.samples.row_data(0).unwrap();
            let west = plot.samples.row_data(1).unwrap();
            assert_eq!((east.label.as_str(), east.value.as_str()), ("East", "9"));
            assert_eq!((west.label.as_str(), west.value.as_str()), ("West", "6"));
            assert!((east.end - 0.6).abs() < 0.0001);
            assert_eq!(west.start, east.end);
            assert_eq!(west.end, 1.0);
        }
    }

    #[test]
    fn grouped_report_bar_tooltip_covers_each_x_slot() {
        use super::desktop_test_support::{run_ui, visible_element};
        use slint::{platform::WindowEvent, LogicalPosition, LogicalSize};
        run_ui(|_| {
            let app = AppWindow::new().unwrap();
            app.window().set_size(LogicalSize::new(1440.0, 1000.0));
            app.set_current_screen(10);
            let mut report = ReportController::new("USD");
            report.apply_report_result(khitmee_erp::report::parse_query_report_response(
                "Revenue", &serde_json::json!({
                    "result": [["East", 8]],
                    "chart": {"type": "bar", "data": {"labels": ["East", "West"], "datasets": [
                        {"name": "Actual", "values": [8, 3]}, {"name": "Budget", "values": [9, 4]},
                        {"name": "Forecast", "values": [10, 5]}
                    ]}}
                }),
            ));
            app.set_report_chart(report.chart_plot());
            let chart = visible_element(&app, "Bar report chart").unwrap();
            let origin = chart.absolute_position();
            let center = origin.x + 60.0 + (chart.size().width - 84.0) / 4.0;
            let tip = "East\nActual  8\nBudget  9\nForecast  10";
            for offset in [-32.0, 0.0, 32.0] {
                app.window().dispatch_event(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(center + offset, origin.y + 130.0),
                });
                assert!(visible_element(&app, tip).is_some(), "missing {tip:?} at offset {offset}");
            }
            app.window().dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(origin.x + 5.0, origin.y + 130.0),
            });
            assert!(visible_element(&app, tip).is_none());
        });
    }

    #[test]
    fn horizontal_report_bar_tooltip_follows_the_hovered_row_end() {
        use super::desktop_test_support::{run_ui, visible_element};
        use slint::{platform::WindowEvent, LogicalPosition, LogicalSize};
        run_ui(|_| {
            let app = AppWindow::new().unwrap();
            app.window().set_size(LogicalSize::new(1440.0, 1000.0));
            app.set_current_screen(10);
            let mut report = ReportController::new("USD");
            report.apply_report_result(khitmee_erp::report::parse_query_report_response(
                "Receivables", &serde_json::json!({
                    "result": [["0-30", 8]],
                    "chart": {"type": "horizontal-bar", "data": {"labels": ["0-30", "31-60"], "datasets": [
                        {"name": "Outstanding", "values": [8, 3]}
                    ]}}
                }),
            ));
            app.set_report_chart(report.chart_plot());
            let chart = visible_element(&app, "Horizontal Bar report chart").unwrap();
            let origin = chart.absolute_position();
            let tip = "0-30\nOutstanding  8";
            app.window().dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(origin.x + 20.0, origin.y + 70.0),
            });
            let tooltip = visible_element(&app, tip).unwrap_or_else(|| panic!("missing {tip:?}"));
            assert!(tooltip.absolute_position().y > origin.y + 20.0);
            assert!(tooltip.absolute_position().x > origin.x + 100.0);
            app.window().dispatch_event(WindowEvent::PointerMoved {
                position: LogicalPosition::new(origin.x + 20.0, origin.y + 2.0),
            });
            assert!(visible_element(&app, tip).is_none());
        });
    }

    #[test]
    fn query_report_chart_uses_only_the_run_response() {
        use super::desktop_test_support::{DeskReply, DeskServer};
        use serde_json::{json, Value};
        use slint::Model;
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        let server = DeskServer::new(|request| {
            let body = serde_json::from_str::<Value>(&request.body).unwrap();
            if request.route != RUN {
                return DeskReply::json(json!({"message": "Logged In"}));
            }
            let mut result = json!({"result": [{"creation_date": "2026-12-08", "first_response_time": 90}]});
            match body["report_name"].as_str().unwrap() {
                "Empty" => result["result"] = json!([]),
                "First Response Time for Issues" => (),
                kind => result["chart"] = json!({
                    "type": kind,
                    "data": {"labels": ["East", "West"], "datasets": [{"name": "Total", "values": [2, 3]}]}
                }),
            }
            DeskReply::json(json!({"message": result}))
        });
        let client = khitmee_erp::ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
        let mut report = crate::frappe_report::ReportController::new("USD");
        for (index, (name, kind, labels)) in [
            ("bar", "Bar", 2), ("line", "Line", 2), ("pie", "Pie", 2), ("donut", "Donut", 2),
            ("First Response Time for Issues", "Line", 1), ("Empty", "", 0),
        ].into_iter().enumerate() {
            report.state_mut().report_name = name.into();
            report.run_active_report(&client, true).unwrap();
            let plot = report.chart_plot();
            assert_eq!(plot.kind, kind);
            assert_eq!(plot.labels.row_count(), labels);
            if name == "line" {
                let left = plot.samples.row_data(0).unwrap();
                let right = plot.samples.row_data(1).unwrap();
                assert_eq!((left.slot, right.slot), (0, 1));
                assert_eq!(right.previous_ratio, left.ratio);
                assert!(right.ratio > left.ratio);
            }
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), index + 2);
            let request = requests.last().unwrap();
            assert_eq!(request.route, RUN);
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "report_name": name, "filters": {}, "ignore_prepared_report": true, "are_default_filters": false
            }));
        }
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
            Route::list_report("Item".into())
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
    fn prepared_query_report_excel_exports_the_synchronous_snapshot() {
        use super::desktop_test_support::{DeskReply, DeskServer};
        use serde_json::{json, Value};
        const RUN: &str = "POST /api/method/frappe.desk.query_report.run";
        let server = DeskServer::new(|request| match request.route.as_str() {
            RUN => DeskReply::json(json!({"message": {
                "columns": ["Region", "Amount:Currency"],
                "result": [["East", 5], ["West", 2], ["Total", 7]], "add_total_row": 1,
            }})),
            _ => DeskReply::json(json!({"message": "ok"})),
        });
        let client = khitmee_erp::ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
        let mut report = ReportController::new("USD");
        report.set_metadata(khitmee_erp::report::parse_report_metadata_doc(&json!({
            "name": "Sales by Region", "prepared_report": 1,
            "filters": [{"fieldname": "company", "label": "Company", "default": "Fixture Co"}],
        })));
        let mut completed_run = report.for_run();
        completed_run.run_active_report(&client, true).unwrap();
        report.set_filter_value("company", "Unapplied Co");
        report.finish_run(completed_run);
        report.toggle_sort(1);

        assert!(report.excel_uses_local_rows());
        assert!(report.query_excel_export().is_none());
        let dir = tempfile::tempdir().unwrap();
        let outcome = report.export_current(ExportFormat::ExcelTsv, Some(dir.path())).unwrap();
        assert_eq!(outcome.path.extension().unwrap(), "tsv");
        assert_eq!(std::fs::read_to_string(outcome.path).unwrap(),
            "\u{feff}Region\tAmount\r\nWest\t2\r\nEast\t5\r\nTotal\t7\r\n");
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[1].route, RUN);
            assert_eq!(serde_json::from_str::<Value>(&requests[1].body).unwrap(), json!({
                "report_name": "Sales by Region", "filters": {"company": "Fixture Co"},
                "ignore_prepared_report": true, "are_default_filters": false,
            }));
        }
        report.run_active_report(&client, false).unwrap();
        assert!(!report.excel_uses_local_rows());
        assert!(report.query_excel_export().is_some());
    }

    #[test]
    fn query_report_excel_download_preserves_sorted_web_row_indexes() {
        use super::desktop_test_support::{DeskReply, DeskServer};
        use serde_json::{json, Value};
        let server = DeskServer::new(|request| match request.route.as_str() {
            "GET /app" => DeskReply::download(r#"<script>frappe.csrf_token = "fixture-csrf";</script>"#),
            "POST /" => DeskReply::download("PK\x03\x04workbook"),
            _ => DeskReply::json(json!({"message": "ok"})),
        });
        let client = khitmee_erp::ErpClient::login(&server.url, "Fixture", "fixture").unwrap();
        client.app_html().unwrap();
        let mut report = ReportController::new("USD");
        report.set_metadata(khitmee_erp::report::parse_report_metadata_doc(&json!({
            "name": "Sales by Region", "filters": [
                {"fieldname": "company", "label": "Company", "default": "Fixture Co"},
                {"fieldname": "with_returns", "label": "With Returns", "fieldtype": "Check", "default": 1},
                {"fieldname": "include_drafts", "label": "Include Drafts", "fieldtype": "Check", "default": 0},
            ],
        })));
        let mut completed_run = report.for_run();
        completed_run.apply_report_result(khitmee_erp::report::parse_query_report_response("Sales by Region", &json!({
            "columns": ["Region", "Amount:Currency"], "result": [["East", 5], {}, ["West", 2], ["Total", 7]],
            "add_total_row": 1,
        })));
        report.set_filter_value("company", "Unapplied Co");
        report.finish_run(completed_run);
        report.toggle_sort(1);
        let dir = tempfile::tempdir().unwrap();
        let path = report.query_excel_export().unwrap().execute(&client, dir.path()).unwrap();
        assert_eq!(path.extension().unwrap(), "xlsx");
        assert_eq!(std::fs::read(path).unwrap(), b"PK\x03\x04workbook");
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests[2].route, "POST /api/method/frappe.core.doctype.access_log.access_log.make_access_log");
        assert_eq!(serde_json::from_str::<Value>(&requests[2].body).unwrap(), json!({
            "doctype": "", "report_name": "Sales by Region",
            "filters": {"company": "Fixture Co", "with_returns": 1}, "file_type": "Excel", "method": "Export"
        }));
        assert_eq!(requests[3].route, "POST /");
        let url = reqwest::Url::parse(&format!("http://fixture/?{}", requests[3].body)).unwrap();
        let form: std::collections::BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(form, [
            ("cmd", "frappe.desk.query_report.export_query"), ("report_name", "Sales by Region"),
            ("custom_columns", "[]"), ("file_format_type", "Excel"),
            ("filters", r#"{"company":"Fixture Co","with_returns":1}"#),
            ("applied_filters", r#"{"Company":"Fixture Co","With Returns":"Yes"}"#),
            ("csrf_token", "fixture-csrf"),
            ("visible_idx", "[2,0]"), ("ignore_visible_idx", "false"), ("csv_delimiter", ","),
            ("csv_quoting", "2"), ("csv_decimal_sep", "."), ("include_indentation", "0"),
            ("include_filters", "0"), ("export_in_background", "0"), ("include_hidden_columns", "0"),
        ].into_iter().map(|(key, value)| (key.into(), value.into())).collect());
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

#[cfg(test)]
#[path = "render_cpu_tests.rs"]
mod render_cpu_tests;
