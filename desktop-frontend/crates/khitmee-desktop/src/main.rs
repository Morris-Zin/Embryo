// Khitmee Desktop native Frappe rendering engine.
#![allow(unused_imports)]
#[cfg(feature = "encrypted-catalog")]
use khitmee_catalog::{hex_key, load_or_create_key, EncryptedStore};
use khitmee_catalog::{CatalogIndex, CatalogItem};
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::{ErpClient, SaleItem};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, PhysicalPosition, PhysicalSize, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

use app_state::desktop_ui::{
    create_splash, focus, set_theme, show_settings, SettingsDialog, StartupSplash, SETTINGS_ROUTE,
};
use frappe_core::integration::sync_views_to_ui;

slint::include_modules!();

pub mod app_state;
pub mod frappe_core;
pub mod format;
pub mod runtime;
pub mod frappe_report;
pub mod frappe_views;
pub mod frappe_workspace;
pub mod frappe_write;
pub use frappe_core::*;

// BEGIN GENERIC FRAPPE RENDERER: metadata-driven engine; no DocType-specific branches or fixtures.
// Re-exported architecture hooks from `frappe_core` submodules.
#[allow(unused_imports)]
pub(crate) use frappe_core::{
    append_frappe_child_table, append_frappe_tree_nodes, frappe_array_member_search,
    frappe_boot_user_can, frappe_child_table_multiple_add, frappe_currency_symbol_for_field,
    frappe_custom_action_labels, frappe_depends_visible, frappe_document_indicator,
    frappe_eval_in_list, frappe_execute_list_formatter, frappe_form_js_disables_form,
    frappe_form_js_hidden_fields, frappe_form_js_read_only_fields, frappe_html_description_height,
    frappe_html_description_parts, frappe_list_definition, frappe_meta_is_tree,
    frappe_meta_is_tree_view, frappe_metadata_width, frappe_parse_list_js, frappe_relative_time,
    frappe_scan_custom_actions, frappe_split_top_level, frappe_tab_has_visible_content,
};

pub(crate) fn frappe_fetch_doctype_metadata(
    client: &ErpClient,
    doctype: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    client.doctype_metadata(doctype)
}

pub(crate) fn frappe_fetch_document(
    client: &ErpClient,
    doctype: &str,
    name: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    client.get_document(doctype, name)
}

#[allow(dead_code)]
pub(crate) fn frappe_fetch_document_list(
    client: &ErpClient,
    doctype: &str,
    fieldnames: &[String],
    filters: &[(String, String)],
    start: usize,
    limit: usize,
    order_by: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    client.document_list(doctype, fieldnames, filters, start, limit, order_by)
}

pub(crate) fn frappe_apply_list_add_permission(app: &AppWindow, can_create: bool) {
    app.set_frappe_show_add(can_create);
}

#[allow(dead_code)]
pub(crate) fn frappe_apply_list_filter_badge(app: &AppWindow, active_filter_count: i32) {
    app.set_frappe_active_filter_count(active_filter_count);
}

#[allow(dead_code)]
pub(crate) fn frappe_apply_form_chrome(
    app: &AppWindow,
    content_height: f32,
    dashboard_border_y: f32,
    custom_actions: ModelRc<FrappeCustomAction>,
    frappe_child_rows: ModelRc<FrappeChildRow>,
) {
    app.set_frappe_content_height(content_height);
    app.set_frappe_dashboard_border_y(dashboard_border_y);
    app.set_frappe_custom_actions(custom_actions);
    app.set_frappe_child_rows(frappe_child_rows);
}

pub(crate) fn frappe_is_multiline_readonly(
    field_read_only: bool,
    is_multiline_control: bool,
) -> bool {
    field_read_only && is_multiline_control
}

pub(crate) fn frappe_code_line_count(value_text: &str) -> usize {
    value_text.split('\n').count().max(1).min(30)
}

pub(crate) fn frappe_custom_action_navigation_start(can_save: bool) -> f32 {
    let navigation_start = if can_save { 989.0 } else { 1051.0 };
    navigation_start
}

#[allow(dead_code)]
pub(crate) fn frappe_legacy_colsize_px(columns: u64) -> f32 {
    // oracle grid.js LEGACY_COLSIZE_TO_PX mapping
    let legacy_px = match columns {
        1 => 60.0,
        2 => 100.0,
        3 => 140.0,
        4 => 200.0,
        5 => 250.0,
        6 => 300.0,
        7 => 350.0,
        8 => 400.0,
        9 => 450.0,
        10 => 500.0,
        11 => 550.0,
        12 => 600.0,
        _ => 0.0,
    };
    let column_width = legacy_px;
    column_width
}

#[allow(dead_code)]
pub(crate) fn frappe_make_section_break(x: f32, y: f32, width: f32) -> FrappeSectionBreak {
    FrappeSectionBreak { x, y, width }
}

#[allow(dead_code)]
pub(crate) fn frappe_meta_default_view_is_tree(meta: &serde_json::Value) -> bool {
    meta.get("default_view")
        .and_then(|value| value.as_str())
        .map(|view| view.eq_ignore_ascii_case("Tree"))
        .unwrap_or(false)
}

#[allow(dead_code)]
pub(crate) fn frappe_tree_node_is_root(node: &FrappeTreeNode) -> bool {
    node.is_root
}

#[allow(dead_code)]
pub(crate) fn frappe_should_hide_empty_read_only_fields(
    hide_empty_read_only_fields: bool,
    read_only_depends_on: Option<&str>,
    link_titles: &HashMap<String, String>,
) -> bool {
    hide_empty_read_only_fields && read_only_depends_on.is_none() && link_titles.is_empty()
}
// END GENERIC FRAPPE RENDERER



fn should_preload_counter_data(initial_screen: Option<&str>, has_warehouse: bool) -> bool {
    match initial_screen {
        Some("sales") | Some("0") | Some("stock-transfer") | Some("transfer") | Some("1")
        | Some("invoice-list") | Some("invoices") | Some("2") | Some("invoice-detail")
        | Some("invoice") | Some("3") | Some("item-search") | Some("4") => true,
        None => has_warehouse,
        // resolve_initial_screen_and_bootstrap maps unrecognized screens to the sales counter.
        Some(_) => !matches!(
            initial_screen,
            Some("frappe-list") | Some("5") | Some("frappe-form") | Some("6")
                | Some("frappe-tree") | Some("7") | Some("login") | Some("frappe-login") | Some("8")
                | Some("workspace") | Some("frappe-workspace") | Some("home") | Some("9")
                | Some("report") | Some("frappe-report") | Some("10") | Some("dashboard")
                | Some("frappe-dashboard") | Some("11") | Some("kanban") | Some("frappe-kanban")
                | Some("12") | Some("calendar") | Some("frappe-calendar") | Some("13")
                | Some("print") | Some("frappe-print") | Some("14")
        ),
    }
}

pub(crate) fn ensure_counter_data_loaded(state: &mut PilotState) {
    if state.counter_data_loaded {
        return;
    }
    let rows = load_catalog(state.counter_catalog_rows)
        .unwrap_or_else(|error| panic!("open the encrypted catalog store: {error}"));
    state.by_code = rows
        .iter()
        .map(|row| (row.item_code.clone(), row.clone()))
        .collect::<HashMap<_, _>>();
    state.catalog_size = rows.len();
    state.catalog = CatalogIndex::rebuild(rows);
    state.invoices = fixture_invoices(state.counter_invoice_rows);
    state.counter_data_loaded = true;
}

thread_local! {
    static PILOT_STATE: RefCell<Option<Rc<RefCell<PilotState>>>> = RefCell::new(None);
}

#[derive(Clone)]
struct PendingCounterPrint {
    voucher_no: String,
    endpoint: String,
    token: String,
    payload: serde_json::Value,
}

fn print_counter_receipt(app: &AppWindow, receipt: PendingCounterPrint, generation: u64) {
    app.set_status_text(format!("Printing {}…", receipt.voucher_no).into());
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || ErpClient::print_receipt(&receipt.endpoint, &receipt.token, &receipt.payload),
        move |app, result| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !state.counter_submit_generation.is_current(generation) {
                    return;
                }
                app.set_counter_submit_busy(false);
                let Some(receipt) = state.pending_counter_print.as_ref() else { return };
                let message = match result {
                    Ok(response) => {
                        let note = if response["dry_run"].as_bool().unwrap_or(false) {
                            "print companion dry-run (nothing printed)"
                        } else {
                            "sent to printer"
                        };
                        let message = format!("Submitted {} — {note}.", receipt.voucher_no);
                        state.pending_counter_print = None;
                        app.set_counter_print_retry(false);
                        message
                    }
                    Err(error) => format!(
                        "Submitted {} — print failed: {}",
                        receipt.voucher_no,
                        khitmee_erp::friendly_message(error.as_ref())
                    ),
                };
                app.set_status_text(message.into());
            });
        },
    );
}

fn reset_counter_draft(app: &AppWindow, state: &mut PilotState) {
    state.lines.clear();
    state.client_voucher_id = new_client_voucher_id();
    state.customer_search_generation.bump();
    state.catalog_generation.bump();
    let default_warehouse = state.warehouses.first()
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    if state.warehouse != default_warehouse || !state.customer.is_empty() {
        state.counter_boot_ready = false;
        state.catalog = CatalogIndex::rebuild(Vec::new());
        state.by_code.clear();
        state.catalog_size = 0;
        app.set_search_results(search_model(&state.catalog, ""));
    }
    state.warehouse = default_warehouse;
    state.customer.clear();
    state.payment_mode.clear();
    state.target_warehouse.clear();
    state.outgoing_stock_entry.clear();
    state.transfer_mode = "direct".into();
    state.print_format = "voucher".into();
    app.set_counter_warehouse_index(0);
    app.set_counter_payment_index(0);
    app.set_counter_target_index(0);
    app.set_counter_mode_index(0);
    app.set_counter_customer_query("".into());
    app.set_counter_outgoing_entry("".into());
    app.set_print_format("voucher".into());
    app.set_search_open(false);
    refresh_voucher(app, state);
}

fn clear_counter_session(app: &AppWindow, state: &mut PilotState) {
    state.counter_boot_generation.bump();
    state.invoice_generation.bump();
    state.counter_submit_generation.bump();
    state.pending_counter_print = None;
    app.set_counter_submit_busy(false);
    app.set_counter_print_retry(false);
    state.counter_boot_pending = false;
    state.counter_boot_ready = false;
    state.warehouses.clear();
    state.customers.clear();
    state.payment_modes.clear();
    state.invoices.clear();
    state.invoice_detail_doc = None;
    state.invoice_detail_name.clear();
    state.sysdefaults = Default::default();
    reset_counter_draft(app, state);
    sync_counter_choice_models(app, state);
}

#[cfg(feature = "encrypted-catalog")]
fn refresh_context_catalog_async(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(client) = desk.workspace.client().cloned() else { return };
    let config = ErpRuntimeConfig::for_session(&client, &desk.workspace.login.username);
    let warehouse = state.warehouse.clone();
    let customer = state.customer.clone();
    let generation = state.catalog_generation.bump();
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || load_live_catalog_scoped(
            &client, &config, &warehouse, (!customer.is_empty()).then_some(customer.as_str()),
        ),
        move |app, result| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !state.catalog_generation.is_current(generation) {
                    return;
                }
                match result {
                    Ok(rows) => {
                        apply_context_catalog(&mut state, rows);
                        app.set_search_open(false);
                        refresh_voucher(&app, &state);
                    }
                    Err(error) => app.set_status_text(format!("Catalog refresh failed: {}", khitmee_erp::friendly_message(error.as_ref())).into()),
                }
            });
        },
    );
}

fn load_counter_route(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &FullDeskControllers,
    screen: i32,
    refresh: bool,
) {
    let Some(client) = desk.workspace.client().cloned() else {
        return;
    };
    match screen {
        2 => refresh_invoice_rows(app, state),
        3 => {
            let name = state.invoice_detail_name.clone();
            refresh_invoice_detail(app, state, &name);
        }
        0 | 1 | 4 if !state.counter_boot_pending && (refresh || !state.counter_boot_ready) => {
            let config = ErpRuntimeConfig::for_session(&client, &desk.workspace.login.username);
            let generation = state.counter_boot_generation.bump();
            state.counter_boot_pending = true;
            app.set_shell_busy(true);
            crate::runtime::spawn_erp(
                app.as_weak(),
                move || fetch_counter_boot_data(&config, client),
                move |app, result| {
                    PILOT_STATE.with(|slot| {
                        let slot = slot.borrow();
                        let Some(state) = slot.as_ref() else { return };
                        let mut state = state.borrow_mut();
                        if !state.counter_boot_generation.is_current(generation) {
                            return;
                        }
                        state.counter_boot_pending = false;
                        if matches!(app.get_current_screen(), 0 | 1 | 4) {
                            app.set_shell_busy(false);
                        }
                        match result {
                            Ok(data) => {
                                state.counter_boot_ready = true;
                                apply_counter_boot_data(&app, &mut state, data);
                            }
                            Err(error) if matches!(app.get_current_screen(), 0 | 1 | 4) => {
                                app.set_status_text(format!("Counter boot data failed: {error}").into());
                            }
                            Err(_) => {}
                        }
                    });
                },
            );
        }
        0 | 1 | 4 => app.set_shell_busy(state.counter_boot_pending),
        _ => {}
    }
}

fn refresh_invoice_rows(app: &AppWindow, state: &mut PilotState) {
    let Some(client) = state.erp_client.clone() else { return };
    let filter = state.invoice_filter.clone();
    let limit = state.invoice_limit;
    let ascending = state.invoice_sort_ascending;
    let generation = state.invoice_generation.bump();
    app.set_shell_busy(true);
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let defaults = client.system_defaults();
            let result = client.sales_invoice_list(&filter, 0, limit, ascending).map(|rows| {
                (rows, client.sales_invoice_count(&filter).ok())
            });
            (defaults, result)
        },
        move |app, (defaults, result)| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if app.get_current_screen() != 2 || !state.invoice_generation.is_current(generation) {
                    return;
                }
                app.set_shell_busy(false);
                state.sysdefaults = defaults;
                apply_invoice_rows(&app, &mut state, result);
            });
        },
    );
}

fn refresh_invoice_detail(app: &AppWindow, state: &mut PilotState, invoice_name: &str) {
    let Some(client) = state.erp_client.clone() else { return };
    let invoice_name = invoice_name.to_owned();
    let generation = state.invoice_generation.bump();
    app.set_shell_busy(true);
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let defaults = client.system_defaults();
            let result = (|| {
                let name = if invoice_name.is_empty() {
                    let rows = client.sales_invoice_list("", 0, 1, false)?;
                    parse_invoice_rows(&rows)
                        .into_iter()
                        .next()
                        .map(|invoice| invoice.name)
                        .ok_or_else(|| khitmee_erp::ErpError("No Sales Invoice was found".into()))?
                } else {
                    invoice_name
                };
                let doc = client.sales_invoice_detail(&name)?;
                Ok((name, doc))
            })();
            (defaults, result)
        },
        move |app, (defaults, result)| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if app.get_current_screen() != 3 || !state.invoice_generation.is_current(generation) {
                    return;
                }
                app.set_shell_busy(false);
                state.sysdefaults = defaults;
                match result {
                    Ok((name, doc)) => {
                        state.invoice_detail_name = name.clone();
                        app.set_shell_breadcrumb(format!("Sales Invoice / {name}").into());
                        apply_invoice_detail(&app, &mut state, &name, Ok(doc));
                    }
                    Err(error) => apply_invoice_detail(&app, &mut state, "", Err(error)),
                }
            });
        },
    );
}

/// Applies a background customer search reply on the UI thread (called from the
/// `spawn_erp` completion, so no polling timer is needed).
fn apply_customer_search_result(
    app: &AppWindow,
    token: u64,
    result: Result<Vec<khitmee_erp::write_path::LinkSearchOption>, String>,
) {
    let Some(state) = PILOT_STATE.with(|slot| slot.borrow().clone()) else {
        return;
    };
    if !state.borrow().customer_search_generation.is_current(token) {
        return;
    }
    let Ok(options) = result else {
        return;
    };
    let mut state_ref = state.borrow_mut();
    for option in options {
        if option.value.trim().is_empty()
            || state_ref.customers.iter().any(|(_, value)| value == &option.value)
        {
            continue;
        }
        let mut label = if option.description.trim().is_empty() {
            option.value.clone()
        } else {
            option.description.clone()
        };
        if state_ref
            .customers
            .iter()
            .any(|(existing, value)| existing == &label && value != &option.value)
        {
            label = format!("{} ({})", label, option.value);
        }
        state_ref.customers.push((label, option.value));
    }
    let query = app.get_customer_filter_text().to_string();
    app.set_customer_options(label_model(&filter_customer_rows(&state_ref.customers, &query)));
}

struct LifecycleContext {
    app: slint::Weak<AppWindow>,
    splash: Option<slint::Weak<StartupSplash>>,
    state: Rc<RefCell<PilotState>>,
    desk: Rc<RefCell<FullDeskControllers>>,
}

thread_local! {
    static LIFECYCLE_CONTEXT: RefCell<Option<LifecycleContext>> = const { RefCell::new(None) };
    static SETTINGS_DIALOG: RefCell<Option<SettingsDialog>> = const { RefCell::new(None) };
}

fn open_settings(app: &AppWindow, desk: &Rc<RefCell<FullDeskControllers>>) {
    match show_settings(app, desk) {
        Ok(settings) => SETTINGS_DIALOG.with(|slot| {
            if let Some(previous) = slot.replace(Some(settings)) {
                let _ = previous.hide();
            }
        }),
        Err(error) => app.set_status_text(format!("Cannot open Settings. {error}").into()),
    }
}

fn handle_forwarded_route(path: Option<String>) {
    LIFECYCLE_CONTEXT.with(|slot| {
        let context = slot.borrow();
        let Some(context) = context.as_ref() else { return };
        if let Some(splash) = context.splash.as_ref().and_then(slint::Weak::upgrade) {
            if splash.window().is_visible() {
                focus(splash.window());
                return;
            }
        }
        let Some(app) = context.app.upgrade() else { return };
        focus(app.window());
        let Some(path) = path else { return };
        if path == SETTINGS_ROUTE {
            open_settings(&app, &context.desk);
            return;
        }
        let mut desk = context.desk.borrow_mut();
        let mut state = context.state.borrow_mut();
        let mut tables = frappe_core::router::RouteTables::from_routes(
            &desk.router.history().cloned().collect::<Vec<_>>(),
        );
        for item in &desk.workspace.workspace.sidebar_items {
            tables.insert_workspace(item.name.clone());
        }
        for name in &state.frappe_doctypes {
            tables.insert_doctype(name.clone());
        }
        let Some(route) = app_state::route_from_frappe_path(&path, &tables) else {
            return;
        };
        if let Route::Counter(screen) = route {
            if desk.workspace.client().is_some() {
                navigate_route(&app, &mut state, &mut desk, Route::Counter(screen));
            } else {
                desk.pending_initial_route = Some(Route::Counter(screen));
            }
            return;
        }
        if desk.workspace.client().is_none() {
            return;
        }
        match route {
            Route::Home { ref workspace } if workspace.is_empty() => {
                drop(state);
                drop(desk);
                frappe_core::integration::open_desk_home(&app, &context.state, &context.desk);
            }
            Route::Print { doctype, name, format } => {
                let client = desk.workspace.client().cloned();
                let _ = desk.views.open_print_preview(&doctype, &name, None);
                let preview = &mut desk.views.print_preview;
                if !format.is_empty() {
                    preview.active_print_format = format;
                }
                if let Some(client) = client.as_ref() {
                    let _ = preview.load_from_erp(client);
                }
                let format = preview.active_print_format.clone();
                sync_views_to_ui(&app, &desk);
                navigate_route(&app, &mut state, &mut desk, Route::Print { doctype, name, format });
            }
            route => {
                if let Some(target) = app_state::navigation_target_for_route(&route) {
                    dispatch_navigation_target(&app, &mut state, &mut desk, target);
                }
            }
        }
    });
}

fn main() -> Result<(), slint::PlatformError> {
    if env::var_os("SLINT_BACKEND").is_none() {
        env::set_var("SLINT_BACKEND", "software");
    }
    let launch_args = crate::app_state::parse_launch_args(env::args().skip(1))
        .unwrap_or_else(|error| {
            eprintln!("khitmee-desktop: {error}");
            std::process::exit(2);
        });
    let primary_instance = match crate::app_state::acquire_single_instance(launch_args.route.as_deref())
        .map_err(|error| slint::PlatformError::Other(format!("Khitmee instance unavailable: {error}")))?
    {
        crate::app_state::InstanceAcquisition::Primary(primary) => primary,
        crate::app_state::InstanceAcquisition::Secondary => return Ok(()),
    };
    let desktop_state_path = crate::app_state::default_state_path();
    let persisted_state = crate::app_state::load_state(&desktop_state_path).ok();
    let desktop_state = persisted_state.clone().unwrap_or_default();
    let show_initial_settings = launch_args.route.as_deref() == Some(SETTINGS_ROUTE);
    let requested_path = launch_args.route.as_deref()
        .filter(|path| *path != SETTINGS_ROUTE)
        .or_else(|| persisted_state.as_ref().map(|state| state.last_route.as_str()));
    let restore_path = requested_path.unwrap_or("/app");
    let restored_route = if env::var("KHITMEE_INITIAL_SCREEN").is_err() {
        let mut tables = desktop_state.route_tables();
        if let Ok(doctypes) = env::var("KHITMEE_FRAPPE_DOCTYPES") {
            for name in doctypes.split(',').map(str::trim).filter(|name| !name.is_empty()) {
                tables.insert_doctype(name);
            }
        }
        requested_path
            .and_then(|path| app_state::route_from_frappe_path(path, &tables))
            .filter(|route| !matches!(route, Route::Login))
    } else {
        None
    };
    if let Some(restored_route) = &restored_route {
        let launch = crate::app_state::legacy_launch_for_route(restored_route);
        env::set_var("KHITMEE_INITIAL_SCREEN", launch.initial_screen.to_string());
        if let Some(doctype) = launch.doctype {
            env::set_var("KHITMEE_FRAPPE_DOCTYPE", doctype);
        }
        if let Some(document) = launch.document {
            env::set_var("KHITMEE_FRAPPE_DOCUMENT", document);
        }
        if let Some(report) = launch.report {
            env::set_var("KHITMEE_REPORT_NAME", report);
        }
    }
    let env_auth = crate::app_state::EnvAuthConfig {
        server_url: env::var("KHITMEE_ERP_URL")
            .ok()
            .filter(|value| !value.trim().is_empty()),
        username: env::var("KHITMEE_ERP_USER")
            .or_else(|_| env::var("KHITMEE_ERP_USERNAME"))
            .ok()
            .filter(|value| !value.trim().is_empty()),
        has_password: env::var("KHITMEE_ERP_PASS")
            .or_else(|_| env::var("KHITMEE_ERP_PASSWORD"))
            .ok()
            .is_some_and(|value| !value.trim().is_empty()),
    };
    let stored_session = if env_auth.has_complete_credentials() {
        None
    } else {
        crate::app_state::load_stored_session(&crate::app_state::KeyringSessionStore::new())
            .unwrap_or_else(|error| {
                eprintln!("khitmee-desktop: {error}");
                None
            })
    };
    let startup_auth_decision = crate::app_state::decide_startup_auth(
        &env_auth,
        stored_session,
        restore_path,
    );
    let catalog_rows = env::var("KHITMEE_CATALOG_ROWS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10_000);
    let invoice_rows = env::var("KHITMEE_INVOICE_ROWS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(10_000);

    let initial_screen = env::var("KHITMEE_INITIAL_SCREEN").ok();
    let preload_counter_data = env_auth.server_url.is_none()
        && !matches!(startup_auth_decision, crate::app_state::StartupAuthDecision::ValidateStoredSession { .. })
        && should_preload_counter_data(
        initial_screen.as_deref(),
        env::var("KHITMEE_ERP_WAREHOUSE").is_ok(),
    );
    let (stored_rows, invoice_seed_rows, counter_data_loaded) = if preload_counter_data {
        (
            load_catalog(catalog_rows)
                .unwrap_or_else(|error| panic!("open the encrypted catalog store: {error}")),
            fixture_invoices(invoice_rows),
            true,
        )
    } else {
        (Vec::new(), Vec::new(), false)
    };
    let by_code = stored_rows
        .iter()
        .map(|row| (row.item_code.clone(), row.clone()))
        .collect::<HashMap<_, _>>();
    let catalog = CatalogIndex::rebuild(stored_rows);
    let runtime_config = ErpRuntimeConfig::from_env();
    let (warehouses, customers, payment_modes, price_list, print_endpoint, print_token) =
        if runtime_config.is_some() {
            empty_counter_context()
        } else {
            fallback_counter_context()
        };
    let warehouse = warehouses
        .first()
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let state = Rc::new(RefCell::new(PilotState {
        catalog_size: catalog.len(),
        catalog,
        by_code,
        lines: Vec::new(),
        invoices: invoice_seed_rows,
        counter_catalog_rows: catalog_rows,
        counter_invoice_rows: invoice_rows,
        counter_data_loaded,
        counter_boot_pending: false,
        counter_boot_ready: false,
        counter_boot_generation: Default::default(),
        invoice_generation: Default::default(),
        catalog_generation: Default::default(),
        counter_submit_generation: Default::default(),
        pending_counter_print: None,
        invoice_filter: String::new(),
        invoice_limit: 20,
        invoice_sort_ascending: false,
        invoice_detail_name: env::var("KHITMEE_INVOICE_NAME").unwrap_or_default().trim().to_owned(),
        client_voucher_id: new_client_voucher_id(),
        warehouses,
        customers,
        payment_modes,
        print_formats: Vec::new(),
        customer_search_generation: crate::runtime::RouteGeneration::default(),
        warehouse,
        target_warehouse: String::new(),
        transfer_mode: "direct".into(),
        outgoing_stock_entry: String::new(),
        customer: String::new(),
        payment_mode: String::new(),
        print_format: "voucher".into(),
        price_list,
        print_endpoint,
        print_token,
        runtime_config: runtime_config.clone(),
        erp_client: None,
        sysdefaults: SysDefaults::default(),
        invoice_detail_doc: None,
        invoice_detail_fields: Vec::new(),
        invoice_detail_items: Vec::new(),
        invoice_detail_dirty: false,
        invoice_detail_editing_index: -1,
        frappe_doctypes: env::var("KHITMEE_FRAPPE_DOCTYPES")
            .ok()
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|values| !values.is_empty())
            .unwrap_or_default(),
        frappe_active_doctype: 0,
        frappe_metadata: HashMap::new(),
        frappe_boot: None,
        frappe_active_workspace: String::new(),
        frappe_icon_sprites: HashMap::new(),
        frappe_icon_cache: HashMap::new(),
        frappe_currency_symbols: HashMap::new(),
        frappe_nav_targets: Vec::new(),
        frappe_filter: String::new(),
        frappe_filters: HashMap::new(),
        frappe_filter_signature: String::new(),
        frappe_sort_field: String::new(),
        frappe_sort_ascending: false,
        frappe_active_tab: 0,
        frappe_collapsed_sections: Vec::new(),
        frappe_current_document: String::new(),
        frappe_current_document_payload: None,
        frappe_form_dirty: false,
        frappe_list_fields: Vec::new(),
        frappe_tree_expanded: Vec::new(),
        frappe_limit: 20,
        frappe_page_size: 20,
    }));
    if let Ok(active) = env::var("KHITMEE_FRAPPE_DOCTYPE") {
        let mut state_ref = state.borrow_mut();
        if let Some(index) = state_ref
            .frappe_doctypes
            .iter()
            .position(|doctype| doctype == &active)
        {
            state_ref.frappe_active_doctype = index;
        } else {
            state_ref.frappe_doctypes.push(active);
            state_ref.frappe_active_doctype = state_ref.frappe_doctypes.len() - 1;
        }
    }

    let app = AppWindow::new()?;
    app.set_shell_sidebar_collapsed(desktop_state.sidebar_collapsed);
    app.window().set_size(PhysicalSize::new(
        desktop_state.window.width,
        desktop_state.window.height,
    ));
    if let (Some(x), Some(y)) = (desktop_state.window.x, desktop_state.window.y) {
        app.window()
            .set_position(PhysicalPosition::new(x, y));
    }
    if desktop_state.window.maximized {
        app.window().set_maximized(true);
    }
    app.set_fixture_note(
        SharedString::from(format!(
            "Fixture-only qualification data: {catalog_rows} catalog rows and {invoice_rows} invoice rows. ERPNext parity is pending live reference capture."
        ))
    );
    {
        let state_ref = state.borrow();
        sync_counter_choice_models(&app, &state_ref);
        app.set_transfer_mode_options(label_model(&[
            ("Direct transfer".to_owned(), "direct".to_owned()),
            ("Dispatch to transit".to_owned(), "dispatch".to_owned()),
            ("Receive from transit".to_owned(), "receive".to_owned()),
        ]));
    }
    let stored_server_url = match &startup_auth_decision {
        crate::app_state::StartupAuthDecision::ValidateStoredSession { session } => {
            Some(session.server_url.clone())
        }
        crate::app_state::StartupAuthDecision::ShowLogin { server_url, .. }
            if !server_url.trim().is_empty() =>
        {
            Some(server_url.clone())
        }
        _ => None,
    };
    let default_server_url = env::var("KHITMEE_ERP_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(stored_server_url)
        .unwrap_or_else(|| "http://127.0.0.1:18086".to_owned());
    let desk = Rc::new(RefCell::new(FullDeskControllers::new(&default_server_url)));
    match restored_route {
        Some(Route::Home { workspace }) => {
            desk.borrow_mut().workspace.workspace.active_workspace = workspace;
        }
        Some(Route::Form { name, .. } | Route::Print { name, .. }) => {
            state.borrow_mut().frappe_current_document = name.clone();
            desk.borrow_mut().active_document = name;
        }
        _ => {}
    }
    match &startup_auth_decision {
        crate::app_state::StartupAuthDecision::ValidateStoredSession { session } => {
            let mut desk_ref = desk.borrow_mut();
            desk_ref.workspace.login.server_url = session.server_url.clone();
            desk_ref.workspace.login.username = session.username.clone();
        }
        crate::app_state::StartupAuthDecision::ShowLogin {
            server_url,
            username,
            ..
        } => {
            let mut desk_ref = desk.borrow_mut();
            if !server_url.trim().is_empty() {
                desk_ref.workspace.login.server_url = server_url.clone();
            }
            if !username.trim().is_empty() {
                desk_ref.workspace.login.username = username.clone();
            }
        }
        crate::app_state::StartupAuthDecision::AutomationLogin => {}
    }
    let theme = match desktop_state.theme.as_str() {
        "dark" => Some(true),
        "light" => Some(false),
        _ => None,
    };
    let mut desk_ref = desk.borrow_mut();
    if let Err(error) = set_theme(&app, &mut desk_ref, theme) {
        app.set_status_text(format!("Dark mode preference was not saved: {error}").into());
    }
    drop(desk_ref);
    PILOT_STATE.with(|slot| *slot.borrow_mut() = Some(state.clone()));
    let initial_screen = resolve_initial_screen_and_bootstrap(&app, &state, &desk);
    let initial_route = desk.borrow().router.current().clone();
    if matches!(initial_route, Route::Counter(_)) && desk.borrow().workspace.login.busy {
        apply_router_route(&app, &Route::Login, false, false);
    } else {
        apply_router_route(&app, &initial_route, false, false);
    }
    if let Route::Counter(screen) = initial_route {
        load_counter_route(&app, &mut state.borrow_mut(), &desk.borrow(), screen, false);
    }
    bind_full_desk_callbacks(&app, &state, &desk);
    let startup_splash = match startup_auth_decision {
        crate::app_state::StartupAuthDecision::ValidateStoredSession { session }
            if initial_screen == 8 => Some(create_splash(&app, session, restore_path.to_owned())?),
        _ => None,
    };
    LIFECYCLE_CONTEXT.with(|slot| {
        *slot.borrow_mut() = Some(LifecycleContext {
            app: app.as_weak(),
            splash: startup_splash.as_ref().map(ComponentHandle::as_weak),
            state: state.clone(),
            desk: desk.clone(),
        });
    });
    primary_instance.start_listener(move |forwarded_path| {
        let _ = slint::invoke_from_event_loop(move || handle_forwarded_route(forwarded_path));
    });
    // Async login restores its pending route with the authenticated client.
    // Starting these legacy loaders here can block the first window on a second login.
    let login_pending = desk.borrow().workspace.login.busy;
    if !login_pending && matches!(initial_screen, 5 | 7) {
        let mut state_ref = state.borrow_mut();
        let mut desk_ref = desk.borrow_mut();
        navigate_frappe_browser(&app, &mut state_ref, &mut desk_ref);
    }
    if !login_pending && initial_screen == 6 {
        let mut state_ref = state.borrow_mut();
        let document_name = configured_document_override().or_else(|| {
            let current = state_ref.frappe_current_document.trim().to_owned();
            (!current.is_empty()).then_some(current)
        });
        if let Some(document_name) = document_name {
            refresh_frappe_form(&app, &mut state_ref, &document_name);
        } else if state_ref.erp_client.is_some() {
            let doctype = active_frappe_doctype(&state_ref).to_owned();
            show_form_pick_document_empty_state(&app, &mut state_ref, &doctype);
        }
    }
    app.set_search_results(search_model(&state.borrow().catalog, "retail"));
    refresh_voucher(&app, &state.borrow());

    app.on_toggle_dark_mode({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut desk_ref = desk.borrow_mut();
            let dark = !app.global::<Theme>().get_dark();
            match set_theme(&app, &mut desk_ref, Some(dark)) {
                Ok(()) => SETTINGS_DIALOG.with(|slot| {
                    if let Some(settings) = slot.borrow().as_ref() {
                        app_state::desktop_ui::apply_settings_theme(settings, dark);
                    }
                }),
                Err(error) => {
                    app.set_status_text(format!("Dark mode preference was not saved: {error}").into());
                }
            }
        }
    });

    app.on_warehouse_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |label| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .warehouses
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.warehouse = value;
                #[cfg(feature = "encrypted-catalog")]
                refresh_context_catalog_async(&app, &state, &desk.borrow());
            }
        }
    });

    app.on_customer_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |label| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .customers
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.customer = value;
                #[cfg(feature = "encrypted-catalog")]
                refresh_context_catalog_async(&app, &state, &desk.borrow());
            }
        }
    });

    app.on_customer_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |filter| {
            let app = app.unwrap();
            let query = filter.trim().to_owned();
            let token = {
                let state_ref = state.borrow();
                app.set_customer_options(label_model(&filter_customer_rows(&state_ref.customers, &query)));
                state_ref.customer_search_generation.bump()
            };
            if query.is_empty() {
                return;
            }
            let Some(client) = state.borrow().erp_client.clone() else {
                return;
            };
            crate::runtime::spawn_erp(
                app.as_weak(),
                move || {
                    client
                        .search_link("Customer", &query, None, None, 20)
                        .map_err(|error| error.to_string())
                },
                move |app, result| {
                    apply_customer_search_result(&app, token, result);
                },
            );
        }
    });

    app.on_payment_selected({
        let state = state.clone();
        move |label| {
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .payment_modes
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.payment_mode = value;
            }
        }
    });

    app.on_target_warehouse_selected({
        let state = state.clone();
        move |label| {
            let mut state = state.borrow_mut();
            state.target_warehouse = state
                .warehouses
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
        }
    });

    app.on_transfer_mode_selected({
        let state = state.clone();
        move |label| {
            state.borrow_mut().transfer_mode = match label.as_str() {
                "Dispatch to transit" => "dispatch".into(),
                "Receive from transit" => "receive".into(),
                _ => "direct".into(),
            };
        }
    });

    app.on_outgoing_stock_entry_edited({
        let state = state.clone();
        move |text| {
            state.borrow_mut().outgoing_stock_entry = text.to_string();
        }
    });

    app.on_search_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |term| {
            let app = app.unwrap();
            let state = state.borrow();
            app.set_search_results(search_model(&state.catalog, term.as_str()));
            app.set_active_search_index(0);
            app.set_search_open(!term.trim().is_empty());
        }
    });

    app.on_sales_scan_accepted({
        let app = app.as_weak();
        let state = state.clone();
        move |term| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let matches = state.catalog.search(term.as_str(), 10);
            app.set_clear_scan_after_accept(!matches.is_empty());
            app.set_search_open(false);
            let active_index = app.get_active_search_index().max(0) as usize;
            if let Some(item) = matches
                .get(active_index)
                .or_else(|| matches.first())
                .cloned()
            {
                add_item_to_draft(&mut state, item);
                refresh_voucher(&app, &state);
            }
        }
    });

    app.on_choose_item({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            app.set_search_open(false);
            if let Some(item) = state.by_code.get(code.as_str()).cloned() {
                add_item_to_draft(&mut state, item);
            } else {
                app.set_status_text("Item no longer exists in the local catalog snapshot".into());
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_remove_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state
                .lines
                .retain(|line| line.item.item_code != code.as_str());
            refresh_voucher(&app, &state);
        }
    });

    app.on_increase_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(line) = state
                .lines
                .iter_mut()
                .find(|line| line.item.item_code == code.as_str())
            {
                line.qty = ((line.qty + 1.0) * 1000.0).round() / 1000.0;
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_decrease_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state
                .lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let next = ((state.lines[position].qty - 1.0) * 1000.0).round() / 1000.0;
                if next <= 0.0 {
                    state.lines.remove(position);
                } else {
                    state.lines[position].qty = next;
                }
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_line_quantity_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |code, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state
                .lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let Some(next) = edited_quantity(value.as_str()) else {
                    refresh_voucher(&app, &state);
                    return;
                };
                if next == 0.0 {
                    state.lines.remove(position);
                } else {
                    state.lines[position].qty = next;
                }
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_line_rate_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |code, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return;
            }
            let Ok(next) = trimmed.parse::<f64>() else {
                return;
            };
            if let Some(line) = state
                .lines
                .iter_mut()
                .find(|line| line.item.item_code == code.as_str())
            {
                line.item.rate = next.max(0.0);
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_clear_lines({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.lines.clear();
            refresh_voucher(&app, &state);
        }
    });

    app.on_print_format_selected({
        let state = state.clone();
        move |value| {
            state.borrow_mut().print_format = if value == "A4" || value == "a4" {
                "a4".into()
            } else if value == "POS receipt" {
                "voucher".into()
            } else {
                value.to_string()
            };
        }
    });

    app.on_screen_navigated({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |screen| {
            if matches!(screen, 0 | 1) {
                navigate_route(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(), Route::Counter(screen));
            }
        }
    });

    app.on_invoice_back_to_list({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if desk.router.previous() == Some(&Route::Counter(2)) {
                navigate_router_history(&app, &mut state, &mut desk, false);
            } else {
                navigate_route(&app, &mut state, &mut desk, Route::Counter(2));
            }
        }
    });

    app.on_submit_print({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            if app.get_counter_submit_busy() {
                return;
            }
            if let Some(receipt) = state.borrow().pending_counter_print.clone() {
                let generation = state.borrow().counter_submit_generation.bump();
                app.set_counter_submit_busy(true);
                print_counter_receipt(&app, receipt, generation);
                return;
            }
            let Some(client) = state.borrow().erp_client.clone() else {
                app.set_status_text("Sign in to submit a voucher.".into());
                return;
            };
            if state.borrow().lines.is_empty() {
                app.set_status_text("Add at least one item before submitting.".into());
                return;
            }
            let sales_mode = app.get_current_screen() != 1;
            let (items, client_voucher_id, warehouse, customer, target_warehouse, transfer_mode, outgoing_stock_entry, price_list, payment_mode, print_format) = {
                let state = state.borrow();
                if sales_mode && state.warehouse.is_empty() {
                    app.set_status_text("Choose a shop warehouse.".into());
                    return;
                }
                if sales_mode && state.customer.is_empty() {
                    app.set_status_text("Choose a customer.".into());
                    return;
                }
                if sales_mode && state.price_list.is_empty() {
                    app.set_status_text("Price list is not configured.".into());
                    return;
                }
                if !sales_mode && state.warehouse.is_empty() {
                    app.set_status_text("Choose a source warehouse.".into());
                    return;
                }
                if !sales_mode && state.target_warehouse.is_empty() {
                    app.set_status_text("Choose a target warehouse.".into());
                    return;
                }
                if !sales_mode && state.warehouse == state.target_warehouse {
                    app.set_status_text("Source and target warehouses must be different.".into());
                    return;
                }
                if !sales_mode && state.transfer_mode == "receive" && state.outgoing_stock_entry.trim().is_empty() {
                    app.set_status_text("Enter the outgoing stock entry to receive.".into());
                    return;
                }
                (
                    state.lines.iter().map(|line| SaleItem {
                        item_code: line.item.item_code.clone(),
                        qty: line.qty,
                        uom: line.item.stock_uom.clone().unwrap_or_else(|| "Nos".into()),
                        rate: sales_mode.then_some(line.item.rate),
                    }).collect::<Vec<_>>(),
                    state.client_voucher_id.clone(),
                    state.warehouse.clone(),
                    state.customer.clone(),
                    state.target_warehouse.clone(),
                    state.transfer_mode.clone(),
                    state.outgoing_stock_entry.clone(),
                    state.price_list.clone(),
                    state.payment_mode.clone(),
                    state.print_format.clone(),
                )
            };
            let generation = state.borrow().counter_submit_generation.bump();
            let (endpoint, token) = {
                let state = state.borrow();
                (state.print_endpoint.clone(), state.print_token.clone())
            };
            app.set_counter_submit_busy(true);
            app.set_status_text("Submitting voucher…".into());
            crate::runtime::spawn_erp(
                app.as_weak(),
                move || {
                    let result = if sales_mode {
                        client.submit_sale(
                            &client_voucher_id, &warehouse, &customer, &price_list, &items,
                            (!payment_mode.is_empty()).then_some(payment_mode.as_str()), &print_format,
                        )
                    } else {
                        client.submit_transfer(
                            &client_voucher_id, &warehouse, &target_warehouse, &transfer_mode,
                            (!outgoing_stock_entry.trim().is_empty()).then_some(outgoing_stock_entry.trim()),
                            &items, &print_format,
                        )
                    };
                    if let (Ok(response), Ok(path)) = (&result, env::var("KHITMEE_NATIVE_OUTCOME")) {
                        write_native_outcome(&path, &client_voucher_id, response);
                    }
                    (client_voucher_id, result)
                },
                move |app, (client_voucher_id, result)| {
                    PILOT_STATE.with(|slot| {
                        let slot = slot.borrow();
                        let Some(state) = slot.as_ref() else { return };
                        let mut state = state.borrow_mut();
                        if !state.counter_submit_generation.is_current(generation) {
                            return;
                        }
                        let response = match result {
                            Ok(response) => response,
                            Err(error) => {
                                app.set_counter_submit_busy(false);
                                app.set_status_text(khitmee_erp::friendly_message(error.as_ref()).into());
                                return;
                            }
                        };
                        if state.client_voucher_id == client_voucher_id {
                            state.lines.clear();
                            state.client_voucher_id = new_client_voucher_id();
                            refresh_voucher(&app, &state);
                        }
                        let voucher_no = response["voucher_no"].as_str().unwrap_or("voucher").to_owned();
                        if let Some(payload) = response.get("receipt_payload") {
                            let receipt = PendingCounterPrint { voucher_no, endpoint, token, payload: payload.clone() };
                            state.pending_counter_print = Some(receipt.clone());
                            print_counter_receipt(&app, receipt, generation);
                            app.set_counter_print_retry(true);
                        } else {
                            app.set_counter_submit_busy(false);
                            app.set_status_text(format!("Submitted {voucher_no} — receipt payload missing.").into());
                        }
                    });
                },
            );
        }
    });

    app.on_invoice_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |filter| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_filter = filter.to_string();
            state.invoice_limit = 20;
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_load_more({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_limit += 20;
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_sort_toggle({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_sort_ascending = !state.invoice_sort_ascending;
            app.set_invoice_sort_label(
                if state.invoice_sort_ascending {
                    "Oldest"
                } else {
                    "Newest"
                }
                .into(),
            );
            refresh_invoice_rows(&app, &mut state);
        }
    });

    app.on_invoice_open({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |invoice_name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.invoice_detail_name = invoice_name.to_string();
            let mut desk_ref = desk.borrow_mut();
            navigate_route(&app, &mut state, &mut desk_ref, Route::Counter(3));
        }
    });

    app.on_invoice_detail_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |label, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_field(&app, &mut state, label.as_str(), value.as_str());
        }
    });

    app.on_invoice_detail_validation_close({
        let app = app.as_weak();
        move || {
            let app = app.unwrap();
            app.set_invoice_detail_validation_title("".into());
            app.set_invoice_detail_validation_text("".into());
        }
    });

    app.on_invoice_detail_item_open({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            open_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_qty_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_qty(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_rate_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_rate(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_code_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            edit_invoice_detail_item_code(&app, &mut state, index, value.as_str());
        }
    });

    app.on_invoice_detail_item_add({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            add_invoice_detail_item(&app, &mut state);
        }
    });

    app.on_invoice_detail_item_select({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            select_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_delete({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            delete_invoice_detail_items(&app, &mut state);
        }
    });

    app.on_invoice_detail_cancel({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let state = state.borrow();
            request_cancel_invoice_detail(&app, &state);
        }
    });

    app.on_invoice_detail_cancel_no({
        let app = app.as_weak();
        move || {
            let app = app.unwrap();
            close_cancel_invoice_detail(&app);
        }
    });

    app.on_invoice_detail_cancel_yes({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            confirm_cancel_invoice_detail(&app, &mut state);
        }
    });

    app.on_invoice_detail_save({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            save_invoice_detail(&app, &mut state, false);
        }
    });

    app.on_invoice_detail_submit({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            save_invoice_detail(&app, &mut state, true);
        }
    });

    app.on_frappe_nav_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(Some(target)) = state.frappe_nav_targets.get(index as usize).cloned() {
                if let Some(existing) = state
                    .frappe_doctypes
                    .iter()
                    .position(|doctype| doctype == &target)
                {
                    state.frappe_active_doctype = existing;
                } else {
                    state.frappe_doctypes.push(target);
                    state.frappe_active_doctype = state.frappe_doctypes.len() - 1;
                }
                state.frappe_filter.clear();
                state.frappe_filters.clear();
                state.frappe_sort_field.clear();
                state.frappe_sort_ascending = false;
                state.frappe_limit = 20;
                let mut desk_ref = desk.borrow_mut();
                navigate_frappe_browser(&app, &mut state, &mut desk_ref);
            }
        }
    });

    app.on_frappe_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |text| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_filter = text.to_string();
            state.frappe_limit = 20;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_filter_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |key, text| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if text.is_empty() {
                state.frappe_filters.remove(key.as_str());
            } else {
                state
                    .frappe_filters
                    .insert(key.to_string(), text.to_string());
            }
            state.frappe_limit = 20;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_sort_column({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some(fieldname) = state.frappe_list_fields.get(index as usize).cloned() else {
                return;
            };
            if fieldname == "_status" {
                return;
            }
            if state.frappe_sort_field == fieldname {
                state.frappe_sort_ascending = !state.frappe_sort_ascending;
            } else {
                state.frappe_sort_field = fieldname;
                state.frappe_sort_ascending = true;
            }
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tab_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = index as usize;
            let document = state.frappe_current_document.clone();
            if !document.is_empty() {
                refresh_frappe_form(&app, &mut state, &document);
            }
        }
    });

    app.on_frappe_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            let fieldtype = state
                .frappe_current_document_payload
                .as_ref()
                .and_then(|_| state.frappe_metadata.get(&doctype))
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .and_then(|meta| {
                    frappe_fields(&meta)
                        .iter()
                        .find(|field| field.get("fieldname").and_then(|item| item.as_str()) == Some(key.as_str()))
                        .and_then(|field| field.get("fieldtype"))
                        .and_then(|value| value.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "Data".to_owned());
            if let Some(document) = state.frappe_current_document_payload.as_mut() {
                if let Some(object) = document.as_object_mut() {
                    object.insert(key.to_string(), frappe_input_json_value(&fieldtype, value.as_str()));
                    state.frappe_form_dirty = true;
                    app.set_frappe_form_dirty(true);
                }
            }
            if fieldtype == "Link" || fieldtype == "Dynamic Link" {
                let link_target = state
                    .frappe_metadata
                    .get(&doctype)
                    .and_then(|payload| frappe_root_meta(payload, &doctype))
                    .and_then(|meta| {
                        frappe_fields(&meta)
                            .iter()
                            .find(|field| field.get("fieldname").and_then(|item| item.as_str()) == Some(key.as_str()))
                            .and_then(|field| field.get("options"))
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_default();
                if !link_target.is_empty() {
                    if let Some(client) = live_erp_client(&mut state) {
                        let mut desk_ref = desk.borrow_mut();
                        let _ = desk_ref.write.trigger_link_search(
                            &client,
                            key.as_str(),
                            key.as_str(),
                            &link_target,
                            value.as_str(),
                            Some(&doctype),
                        );
                        crate::frappe_core::integration::sync_write_dialogs_to_ui(&app, &desk_ref);
                    }
                }
            }
            if fieldtype == "Check" {
                let document_name = state.frappe_current_document.clone();
                refresh_frappe_form(&app, &mut state, &document_name);
            }
        }
    });

    app.on_frappe_refresh_clicked({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if app.get_current_screen() == 6 {
                let document = state.frappe_current_document.clone();
                if !document.is_empty() {
                    refresh_frappe_form(&app, &mut state, &document);
                }
            } else {
                refresh_frappe_list(&app, &mut state);
            }
        }
    });

    app.on_frappe_add_clicked({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let doctype = active_frappe_doctype(&state).to_owned();
            state.frappe_current_document = String::new();
            state.frappe_current_document_payload = Some(serde_json::json!({
                "doctype": doctype,
                "docstatus": 0,
            }));
            state.frappe_form_dirty = true;
            state.frappe_active_tab = 0;
            refresh_frappe_form(&app, &mut state, "");
            let mut desk_ref = desk.borrow_mut();
            navigate_route(
                &app,
                &mut state,
                &mut desk_ref,
                Route::NewForm { doctype },
            );
        }
    });

    app.on_frappe_primary_action({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some(client) = live_erp_client(&mut state) else {
                app.set_status_text("ERP login failed while saving original Frappe document".into());
                return;
            };
            let Some(document) = state.frappe_current_document_payload.clone() else {
                return;
            };
            let doctype = active_frappe_doctype(&state).to_owned();
            let is_submit = state
                .frappe_metadata
                .get(&doctype)
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .is_some_and(|meta| {
                    frappe_boolish(meta.get("is_submittable"))
                        && !state.frappe_form_dirty
                        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 0
                });
            let is_cancel = state
                .frappe_metadata
                .get(&doctype)
                .and_then(|payload| frappe_root_meta(payload, &doctype))
                .is_some_and(|meta| {
                    frappe_boolish(meta.get("is_submittable"))
                        && document.get("docstatus").and_then(|value| value.as_i64()).unwrap_or(0) == 1
                });
            let result = if is_cancel {
                let name = document.get("name").and_then(|value| value.as_str()).unwrap_or_default();
                client.cancel_document(&doctype, name)
            } else if is_submit {
                client.submit_document(&document)
            } else {
                client.save_document(&document)
            };
            let assigned_name = result
                .as_ref()
                .ok()
                .and_then(|payload| {
                    payload.get("name").and_then(|value| value.as_str()).map(str::to_owned)
                        .or_else(|| {
                            payload.get("docs").and_then(|docs| docs.as_array()).and_then(|docs| docs.first())
                                .and_then(|doc| doc.get("name")).and_then(|value| value.as_str()).map(str::to_owned)
                        })
                });
            match result {
                Ok(_) => {
                    state.frappe_form_dirty = false;
                    state.frappe_current_document_payload = None;
                    if let Some(name) = assigned_name {
                        if state.frappe_current_document.is_empty() {
                            state.frappe_current_document = name;
                        }
                    }
                    let document_name = state.frappe_current_document.clone();
                    app.set_status_text(if is_submit { "Document submitted" } else { "Document saved" }.into());
                    refresh_frappe_form(&app, &mut state, &document_name);
                    refresh_frappe_list(&app, &mut state);
                }
                Err(error) => {
                    app.set_status_text(format!("Frappe document save failed: {error}").into());
                }
            }
        }
    });

    app.on_frappe_open_row({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = 0;
            state.frappe_current_document = name.to_string();
            state.frappe_current_document_payload = None;
            state.frappe_form_dirty = false;
            let doctype = active_frappe_doctype(&state).to_owned();
            refresh_frappe_form(&app, &mut state, name.as_str());
            let mut desk_ref = desk.borrow_mut();
            navigate_route(
                &app,
                &mut state,
                &mut desk_ref,
                Route::Form {
                    doctype,
                    name: name.to_string(),
                },
            );
        }
    });

    app.on_frappe_load_more({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_limit += state.frappe_page_size.max(20);
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_page_size_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |size| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let size = size.max(20) as usize;
            state.frappe_page_size = size;
            state.frappe_limit = size;
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_back_to_list({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk_ref = desk.borrow_mut();
            navigate_frappe_browser(&app, &mut state, &mut desk_ref);
        }
    });

    app.on_frappe_tree_toggle({
        let app = app.as_weak();
        let state = state.clone();
        move |value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if let Some(position) = state.frappe_tree_expanded.iter().position(|expanded| expanded == value.as_str()) {
                state.frappe_tree_expanded.remove(position);
            } else {
                state.frappe_tree_expanded.push(value.to_string());
            }
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tree_expand_collapse({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let model = app.get_frappe_tree_nodes();
            let mut visible_expandable = Vec::new();
            let mut any_collapsed = false;
            for index in 0..model.row_count() {
                if let Some(node) = model.row_data(index) {
                    if node.expandable && !node.is_root {
                        visible_expandable.push(node.value.to_string());
                        if !node.expanded {
                            any_collapsed = true;
                        }
                    }
                }
            }
            if any_collapsed {
                state.frappe_tree_expanded = visible_expandable;
            } else {
                state.frappe_tree_expanded.clear();
            }
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tree_open({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = 0;
            state.frappe_current_document = name.to_string();
            state.frappe_current_document_payload = None;
            state.frappe_form_dirty = false;
            let doctype = active_frappe_doctype(&state).to_owned();
            refresh_frappe_form(&app, &mut state, name.as_str());
            let mut desk_ref = desk.borrow_mut();
            navigate_route(
                &app,
                &mut state,
                &mut desk_ref,
                Route::Form {
                    doctype,
                    name: name.to_string(),
                },
            );
        }
    });

    app.window().on_close_requested({
        let app = app.as_weak();
        let desk = desk.clone();
        let desktop_state_path = desktop_state_path.clone();
        let state = state.clone();
        let restore_path = restore_path.to_owned();
        move || {
            if let Some(app) = app.upgrade() {
                let size = app.window().size();
                let position = app.window().position();
                let desk = desk.borrow();
                let route = desk.router.current();
                let last_route = if matches!(route, Route::Login) {
                    desk.router.history().filter(|route| !matches!(route, Route::Login)).last()
                } else {
                    Some(route)
                };
                let mut workspace_names: Vec<String> = desk.workspace.workspace.sidebar_items
                    .iter()
                    .map(|item| item.name.clone())
                    .collect();
                if workspace_names.is_empty() {
                    workspace_names.clone_from(&desktop_state.workspace_names);
                }
                let mut doctype_names = desktop_state.doctype_names.clone();
                for name in &state.borrow().frappe_doctypes {
                    if !doctype_names.contains(name) {
                        doctype_names.push(name.clone());
                    }
                }
                let snapshot = app_state::DesktopState {
                    last_route: last_route
                        .map(app_state::route_to_frappe_path)
                        .unwrap_or_else(|| restore_path.clone()),
                    window: crate::app_state::WindowState {
                        width: size.width.max(1024),
                        height: size.height.max(680),
                        x: Some(position.x),
                        y: Some(position.y),
                        maximized: app.window().is_maximized(),
                    },
                    sidebar_collapsed: app.get_shell_sidebar_collapsed(),
                    theme: if app.global::<Theme>().get_dark() {
                        "dark".to_owned()
                    } else {
                        "light".to_owned()
                    },
                    workspace_slugs: desktop_state.workspace_slugs.clone(),
                    workspace_names,
                    doctype_names,
                    last_page: match last_route {
                        Some(Route::Page { page }) => Some(page.clone()),
                        None => desktop_state.last_page.clone(),
                        _ => None,
                    },
                    ..app_state::DesktopState::default()
                };
                if let Err(error) = crate::app_state::save_state_atomic(&desktop_state_path, &snapshot) {
                    eprintln!("khitmee-desktop: {error}");
                }
            }
            SETTINGS_DIALOG.with(|slot| {
                if let Some(settings) = slot.take() {
                    let _ = settings.hide();
                }
            });
            CloseRequestResponse::HideWindow
        }
    });

    if let Some(splash) = &startup_splash {
        splash.show()?;
        splash.invoke_retry();
    } else {
        app.show()?;
        if show_initial_settings {
            open_settings(&app, &desk);
        }
    }
    let result = slint::run_event_loop();
    // The workspace callback context retains the controllers in thread-local storage.
    // Release blocking HTTP clients before Windows shuts down their worker threads.
    state.borrow_mut().erp_client = None;
    desk.borrow_mut().workspace.expire_local_session("");
    SETTINGS_DIALOG.with(|slot| drop(slot.take()));
    LIFECYCLE_CONTEXT.with(|slot| drop(slot.take()));
    PILOT_STATE.with(|slot| drop(slot.take()));
    result
}

#[cfg(test)]
mod tests {
    use super::edited_quantity;

    #[test]
    fn edited_quantity_rejects_nonnumeric_input() {
        assert_eq!(edited_quantity("abc"), None);
    }

    #[test]
    fn edited_quantity_preserves_empty_as_removal_signal() {
        assert_eq!(edited_quantity(""), Some(0.0));
    }

    #[test]
    fn edited_quantity_accepts_fractional_values() {
        assert_eq!(edited_quantity("2.5"), Some(2.5));
    }
}

#[cfg(test)]
mod frappe_architecture_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stock_entry_list_uses_document_name_as_title_and_generic_status() {
        let meta = json!({
            "name": "Stock Entry",
            "is_submittable": 1,
            "fields": [
                {"fieldname":"stock_entry_type","label":"Stock Entry Type","fieldtype":"Link","in_list_view":1},
                {"fieldname":"purpose","label":"Purpose","fieldtype":"Data","in_list_view":1},
                {"fieldname":"from_warehouse","label":"Default Source Warehouse","fieldtype":"Link","in_list_view":1}
            ]
        });
        let definition = frappe_list_definition(&meta);
        assert_eq!(definition[0].0, "name");
        assert_eq!(definition[0].1, "ID");
        assert_eq!(definition[1].0, "_status");
        assert_eq!(
            definition
                .iter()
                .filter(|(fieldname, _, _, _, _)| fieldname == "name")
                .count(),
            1
        );
        assert!(definition
            .iter()
            .any(|(fieldname, _, _, _, _)| fieldname == "stock_entry_type"));
    }

    #[test]
    fn sales_invoice_list_uses_title_field_then_status_then_document_id() {
        let meta = json!({
            "name": "Sales Invoice",
            "title_field": "customer_name",
            "is_submittable": 1,
            "fields": [
                {"fieldname":"customer_name","label":"Customer Name","fieldtype":"Small Text","in_list_view":1},
                {"fieldname":"posting_date","label":"Posting Date","fieldtype":"Date","in_list_view":1},
                {"fieldname":"grand_total","label":"Grand Total","fieldtype":"Currency","in_list_view":1},
                {"fieldname":"status","label":"Status","fieldtype":"Select","in_list_view":1}
            ]
        });
        let definition = frappe_list_definition(&meta);
        assert_eq!(definition[0].0, "customer_name");
        assert_eq!(definition[1].0, "_status");
        assert_eq!(definition.last().unwrap().0, "name");
        assert!(definition.iter().any(|(_, _, _, currency, _)| *currency));
    }

    #[test]
    fn frappe_depends_visibility_evaluates_common_metadata_expressions() {
        let doc = json!({"docstatus":1,"is_pos":0,"is_consolidated":0,"is_return":0,"is_debit_note":0,"customer":"CUST-1","return_against":null});
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:doc.docstatus==0"}),
            &doc
        ));
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:(doc.is_pos && doc.is_consolidated)"}),
            &doc
        ));
        assert!(frappe_depends_visible(
            &json!({"depends_on":"eval: !doc.is_debit_note"}),
            &doc
        ));
        assert!(frappe_depends_visible(
            &json!({"depends_on":"customer"}),
            &doc
        ));
        assert!(!frappe_depends_visible(
            &json!({"depends_on":"eval:doc.return_against || doc.is_debit_note"}),
            &doc
        ));
        assert!(frappe_depends_visible(&json!({"depends_on":""}), &doc));
    }

    #[test]
    fn read_only_depends_on_marks_saved_document_fields_read_only() {
        let field = json!({"read_only_depends_on":"eval:!doc.__islocal"});
        assert!(frappe_depends_visible(field.get("read_only_depends_on").unwrap(), &json!({})));
    }

    #[test]
    fn bounded_form_js_interprets_toggle_enable_arrays() {
        let meta = json!({"__js":"frappe.ui.form.on('Example',{refresh(frm){frm.toggle_enable([\"is_group\",\"company\"], doc.__islocal);}});"});
        let read_only = frappe_form_js_read_only_fields(&meta, None, &json!({}));
        assert!(read_only.contains("is_group"));
        assert!(read_only.contains("company"));
    }

    #[test]
    fn js_subset_evaluates_form_newness() {
        let locals = std::collections::HashMap::new();
        let value = frappe_eval_js_subset("!frm.is_new()", &json!({}), &locals);
        assert_eq!(value, Some(json!(true)));
    }

    #[test]
    fn bounded_form_js_interprets_conditional_custom_buttons() {
        let js = r##"
        frappe.ui.form.on("Example", {
            refresh: function (frm) {
                if (!frm.is_new()) {
                    frm.add_custom_button(__("Update Name"), function () {});
                }
                frm.events.hide_unhide_group_ledger(frm);
                if (!frm.doc.__islocal) {
                    frm.add_custom_button(__("Chart"), function () {});
                    frm.add_custom_button(__("Budget"), function () {});
                }
            },
            hide_unhide_group_ledger(frm) {
                let doc = frm.doc;
                if (doc.is_group == 1) {
                    frm.add_custom_button(__("Convert to Non-Group"), () => {});
                } else if (doc.is_group == 0) {
                    frm.add_custom_button(__("Convert to Group"), () => {});
                }
            },
        });
        "##;
        let meta = json!({"__js": js});
        let labels = frappe_custom_action_labels(&meta, &json!({"is_group": 0}));
        assert_eq!(labels, vec!["Update Name", "Convert to Group", "Chart", "Budget"]);
    }
}

#[cfg(test)]
mod frappe_condition_tests {
    use super::*;

    #[test]
    fn bounded_dependency_expressions_match_declarative_frappe_semantics() {
        let doc = serde_json::json!({
            "docstatus": 0,
            "asset_items": [{"name": "row"}],
            "created_through_portal": 1,
            "frequency": "Monthly",
            "repeat_on_last_day": 0,
            "rule": "Round Robin",
            "report_type": "Script Report"
        });
        assert!(frappe_eval_condition_expression("doc.docstatus == 0 || (doc.service_items && doc.service_items.length)", &doc));
        assert!(frappe_eval_condition_expression("doc.docstatus == 0 || (doc.asset_items && doc.asset_items.length)", &doc));
        assert!(frappe_eval_condition_expression("doc.created_through_portal === 1", &doc));
        assert!(frappe_eval_condition_expression("in_list(['Round Robin', \"Load Balancing\"], doc.rule)", &doc));
        assert!(frappe_eval_condition_expression("doc.report_type !== 'Report Builder'", &doc));
        assert!(frappe_eval_condition_expression("doc.frequency === 'Monthly' && !doc.repeat_on_last_day", &doc));
        assert!(!frappe_eval_condition_expression("doc.frequency === 'Weekly'", &doc));
    }
}


#[cfg(test)]
mod counter_preload_tests {
    use super::should_preload_counter_data;

    #[test]
    fn test_should_preload_counter_data() {
        assert!(should_preload_counter_data(Some("sales"), false));
        assert!(should_preload_counter_data(Some("4"), false));
        assert!(should_preload_counter_data(None, true));
        assert!(should_preload_counter_data(Some("unrecognized"), false));
        assert!(!should_preload_counter_data(Some("home"), false));
        assert!(!should_preload_counter_data(Some("report"), true));
        assert!(!should_preload_counter_data(None, false));
    }
}
