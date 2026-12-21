// Khitmee Desktop native Frappe rendering engine.
use khitmee_catalog::CatalogIndex;
use khitmee_erp::sysdefaults::SysDefaults;
use khitmee_erp::{ErpClient, SaleItem};
use slint::{CloseRequestResponse, ComponentHandle, Model, SharedString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::env;
use std::rc::Rc;

use app_state::desktop_ui::{
    bind_saved_session_startup, focus, set_theme, show_settings, SettingsDialog, SETTINGS_ROUTE,
};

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
pub(crate) use frappe_core::{
    frappe_boot_user_can, frappe_currency_symbol_for_field, frappe_custom_action_labels,
    frappe_html_description_parts, frappe_meta_is_tree_view, frappe_metadata_width,
    frappe_relative_time,
};
#[cfg(test)]
pub(crate) use frappe_core::{
    append_frappe_tree_nodes, frappe_depends_visible, frappe_execute_list_formatter,
    frappe_form_js_hidden_fields, frappe_form_js_read_only_fields, frappe_list_definition,
    frappe_meta_is_tree, frappe_parse_list_js, frappe_tab_has_visible_content,
};

pub(crate) fn frappe_fetch_doctype_metadata(
    client: &ErpClient,
    doctype: &str,
) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
    client.doctype_metadata(doctype)
}

pub(crate) fn frappe_apply_list_add_permission(app: &AppWindow, can_create: bool) {
    app.set_frappe_show_add(can_create);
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

thread_local! {
    static PILOT_STATE: RefCell<Option<Rc<RefCell<PilotState>>>> = RefCell::new(None);
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingCounterPrint {
    pub(crate) voucher_no: String,
    pub(crate) endpoint: String,
    pub(crate) token: String,
    pub(crate) payload: serde_json::Value,
    pub(crate) attempted: bool,
}

fn start_counter_print(app: &AppWindow, state: &mut PilotState, receipt: &str) {
    let Some(receipt) = state.pending_counter_prints.iter_mut().find(|pending| pending.voucher_no == receipt) else {
        return;
    };
    receipt.attempted = true;
    app.set_counter_print_busy(true);
    print_counter_receipt(app, receipt.clone(), state.counter_print_generation.bump());
}

fn print_counter_receipt(app: &AppWindow, receipt: PendingCounterPrint, generation: u64) {
    app.set_status_text(format!("Printing {}…", receipt.voucher_no).into());
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let result = ErpClient::print_receipt(&receipt.endpoint, &receipt.token, &receipt.payload);
            (receipt.voucher_no, result)
        },
        move |app, (voucher_no, result)| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !state.counter_print_generation.is_current(generation) {
                    return;
                }
                app.set_counter_print_busy(false);
                let message = match result {
                    Ok(response) => {
                        let note = if response["dry_run"].as_bool().unwrap_or(false) {
                            "print companion dry-run (nothing printed)"
                        } else {
                            "sent to printer"
                        };
                        state.pending_counter_prints.retain(|receipt| receipt.voucher_no != voucher_no);
                        let _ = frappe_core::sale_posting::save_counter_recovery(&state);
                        format!("Submitted {voucher_no} — {note}.")
                    }
                    Err(error) => {
                        let _ = frappe_core::sale_posting::save_counter_recovery(&state);
                        format!(
                            "Submitted {} — print failed: {}",
                            voucher_no,
                            khitmee_erp::friendly_message(error.as_ref())
                        )
                    }
                };
                app.set_counter_print_retry(state.pending_counter_prints.iter().any(|receipt| receipt.attempted));
                app.set_status_text(message.into());
                if let Some(next) = state.pending_counter_prints.iter().find(|receipt| !receipt.attempted) {
                    let voucher_no = next.voucher_no.clone();
                    start_counter_print(&app, &mut state, &voucher_no);
                }
            });
        },
    );
}

fn counter_draft_locked(app: &AppWindow) -> bool {
    app.get_counter_submit_busy() || app.get_counter_loading() || app.get_shell_busy()
}

fn reset_counter_draft(app: &AppWindow, state: &mut PilotState) {
    state.clear_counter_lines();
    state.customer_search_generation.bump();
    state.customer.clear();
    state.payment_mode.clear();
    state.target_warehouse.clear();
    state.outgoing_stock_entry.clear();
    state.transfer_mode = "direct".into();
    state.print_format = "voucher".into();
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
    clear_counter_session_inner(app, state, false);
}

fn clear_counter_session_preserving_pending(app: &AppWindow, state: &mut PilotState) {
    clear_counter_session_inner(app, state, true);
}

fn clear_counter_session_inner(app: &AppWindow, state: &mut PilotState, preserve_pending: bool) {
    state.counter_boot_generation.bump();
    state.counter_submit_generation.bump();
    state.counter_print_generation.bump();
    let _ = frappe_core::sale_posting::save_counter_recovery(state);
    if !preserve_pending {
        state.clear_counter_submission();
        state.pending_counter_prints.clear();
        state.counter_recovery_owner = None;
    }
    app.set_counter_submit_busy(false);
    app.set_counter_sale_review(false);
    app.set_counter_transfer_review(false);
    app.set_counter_print_busy(false);
    app.set_counter_loading(false);
    app.set_counter_load_error("".into());
    app.set_counter_pricing_ready(false);
    app.set_counter_print_retry(
        preserve_pending
            && state
                .pending_counter_prints
                .iter()
                .any(|receipt| receipt.attempted),
    );
    state.counter_boot_pending = None;
    state.counter_boot_mode = None;
    state.counter_draft_mode = None;
    state.warehouse.clear();
    state.catalog = CatalogIndex::default();
    state.by_code.clear();
    state.catalog_size = 0;
    app.set_counter_warehouse_index(0);
    app.set_search_results(search_model(&state.catalog, ""));
    state.warehouses.clear();
    state.customers.clear();
    state.payment_modes.clear();
    state.invoices.clear();
    state.invoice_write_session.bump();
    state.pending_invoice_writes.clear();
    clear_invoice_detail(app, state);
    state.invoice_detail_name.clear();
    state.sysdefaults = Default::default();
    if !preserve_pending {
        reset_counter_draft(app, state);
    }
    sync_counter_choice_models(app, state);
}

fn counter_mode(screen: i32) -> Option<&'static str> {
    match screen {
        0 | 4 => Some("sales"),
        1 => Some("transfer"),
        _ => None,
    }
}

#[cfg(feature = "encrypted-catalog")]
fn refresh_context_catalog_async(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers) {
    let Some(mode) = counter_mode(app.get_current_screen()) else { return };
    let Some(client) = desk.workspace.client().cloned() else { return };
    let mut config = ErpRuntimeConfig::for_session(&client, &desk.workspace.login.username);
    config.price_list.clone_from(&state.price_list);
    let warehouse = state.warehouse.clone();
    let customer = state.customer.clone();
    let generation = start_counter_boot(app, state, mode);
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || khitmee_erp::views::retry_when_busy(|| load_live_catalog_scoped(
            &client, &config, &warehouse, (mode == "sales" && !customer.is_empty()).then_some(customer.as_str()),
        )),
        move |app, result| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !finish_counter_load(&app, &mut state, generation) {
                    return;
                }
                match result {
                    Ok(rows) => {
                        state.counter_boot_mode = Some(mode);
                        apply_context_catalog(&mut state, rows);
                        app.set_search_open(false);
                        refresh_voucher(&app, &state);
                        show_counter_ready_status(&app, &state, mode);
                        load_transfer_rates(&app, &mut state);
                    }
                    Err(error) => {
                        show_counter_load_error(&app, format!("item catalog: {}", khitmee_erp::friendly_message(error.as_ref())));
                    }
                }
            });
        },
    );
}

fn start_counter_boot(app: &AppWindow, state: &mut PilotState, mode: &'static str) -> u64 {
    state.counter_boot_mode = None;
    for line in &mut state.lines {
        line.valuation_rate = None;
    }
    let generation = start_counter_load(app, state, mode);
    refresh_voucher(app, state);
    generation
}

fn start_counter_load(app: &AppWindow, state: &mut PilotState, mode: &'static str) -> u64 {
    state.counter_boot_pending = Some(mode);
    app.set_counter_pricing_ready(false);
    app.set_counter_load_error("".into());
    app.set_counter_loading(true);
    state.counter_boot_generation.bump()
}

fn finish_counter_load(app: &AppWindow, state: &mut PilotState, generation: u64) -> bool {
    if !state.counter_boot_generation.is_current(generation) {
        return false;
    }
    state.counter_boot_pending = None;
    app.set_counter_loading(false);
    true
}

fn show_counter_load_error(app: &AppWindow, error: String) {
    eprintln!("Counter load failed: {error}");
    app.set_counter_load_error(format!("Could not load {error}").into());
}

fn load_transfer_rates(app: &AppWindow, state: &mut PilotState) {
    if counter_mode(app.get_current_screen()) != Some("transfer")
        || state.counter_boot_mode != Some("transfer") || state.counter_draft_locked()
    {
        return;
    }
    let Some(client) = state.erp_client.clone() else { return };
    let items = state.lines.iter()
        .filter(|line| line.valuation_rate.is_none() && state.by_code.contains_key(&line.item.item_code))
        .map(|line| line.item.item_code.clone())
        .collect::<Vec<_>>();
    if items.is_empty() {
        app.set_counter_load_error("".into());
        return;
    }
    let warehouse = state.warehouse.clone();
    let generation = start_counter_load(app, state, "transfer");
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let mut rates = HashMap::new();
            for item in items {
                match fetch_transfer_valuation_rate(&client, &warehouse, &item) {
                    Ok(rate) => { rates.insert(item, rate); }
                    Err(error) => return (rates, Some(error)),
                }
            }
            (rates, None)
        },
        move |app, (rates, error)| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !finish_counter_load(&app, &mut state, generation) {
                    return;
                }
                for line in &mut state.lines {
                    if let Some(&rate) = rates.get(&line.item.item_code) {
                        line.valuation_rate = Some(rate);
                    }
                }
                if let Some(error) = error {
                    show_counter_load_error(&app, error);
                }
                refresh_voucher(&app, &state);
            });
        },
    );
}

fn show_counter_ready_status(app: &AppWindow, state: &PilotState, mode: &str) {
    if counter_mode(app.get_current_screen()) != Some(mode) {
        return;
    }
    if state.lines.iter().any(|line| !state.by_code.contains_key(&line.item.item_code)) {
        app.set_status_text("Remove items that are unavailable in the refreshed catalog before submitting.".into());
    } else if state.pending_counter_prints.is_empty() {
        app.set_status_text("Ready. Scan a barcode or press F2 to search.".into());
    }
}

fn load_counter_route(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &FullDeskControllers,
    screen: i32,
    refresh: bool,
) {
    if desk.sidebar_pending {
        if screen == 3 {
            clear_invoice_detail(app, state);
        }
        if counter_mode(screen).is_some() {
            if !state.counter_submission_pending() {
                app.set_counter_loading(true);
            }
        } else {
            app.set_shell_busy(true);
        }
        return;
    }
    let Some(client) = desk.workspace.client().cloned() else {
        return;
    };
    match screen {
        2 => refresh_invoice_rows(app, state),
        3 => {
            let name = state.invoice_detail_name.clone();
            refresh_invoice_detail(app, state, &name);
        }
        0 | 1 | 4 => {
            if state.counter_submission_pending() {
                app.set_counter_loading(false);
                return;
            }
            let mode = counter_mode(screen).expect("editable counter screen");
            if state.switch_counter_mode(mode) {
                reset_counter_draft(app, state);
            }
            if state.counter_boot_pending == Some(mode) {
                return;
            }
            if !refresh && state.counter_boot_mode == Some(mode) {
                app.set_counter_loading(false);
                refresh_voucher(app, state);
                show_counter_ready_status(app, state, mode);
                if app.get_counter_load_error().is_empty() {
                    load_transfer_rates(app, state);
                }
                return;
            }
            let config = ErpRuntimeConfig::for_session(&client, &desk.workspace.login.username);
            let selected_warehouse = state.warehouse.clone();
            let customer = state.customer.clone();
            let generation = start_counter_boot(app, state, mode);
            crate::runtime::spawn_erp(
                app.as_weak(),
                move || fetch_counter_boot_data(&config, client, mode, &selected_warehouse, &customer),
                move |app, result| {
                    PILOT_STATE.with(|slot| {
                        let slot = slot.borrow();
                        let Some(state) = slot.as_ref() else { return };
                        let mut state = state.borrow_mut();
                        if !finish_counter_load(&app, &mut state, generation) {
                            return;
                        }
                        match result {
                            Ok(data) => {
                                let warehouse_changed = !state.warehouse.is_empty()
                                    && state.warehouse != data.warehouse;
                                if warehouse_changed {
                                    reset_counter_draft(&app, &mut state);
                                }
                                state.counter_boot_mode = data.catalog.is_ok().then_some(mode);
                                let catalog_error = apply_counter_boot_data(&app, &mut state, data);
                                if counter_mode(app.get_current_screen()) == Some(mode) {
                                    if warehouse_changed {
                                        app.set_status_text("The selected warehouse is unavailable. The draft was cleared.".into());
                                    } else {
                                        show_counter_ready_status(&app, &state, mode);
                                    }
                                }
                                if let Some(error) = catalog_error {
                                    show_counter_load_error(&app, format!("item catalog: {error}"));
                                } else {
                                    load_transfer_rates(&app, &mut state);
                                }
                            }
                            Err(error) => show_counter_load_error(&app, error),
                        }
                    });
                },
            );
        }
        _ => {}
    }
}

fn resume_counter_after_submit(app: &AppWindow, state: &mut PilotState) {
    let screen = app.get_current_screen();
    let Some(mode) = counter_mode(screen) else { return };
    if state.counter_draft_mode == Some(mode) {
        return;
    }
    LIFECYCLE_CONTEXT.with(|slot| {
        if let Some(context) = slot.borrow().as_ref() {
            load_counter_route(app, state, &context.desk.borrow(), screen, false);
        }
    });
}

fn finish_counter_post(
    app: &AppWindow,
    state: &mut PilotState,
    id: &str,
    result: khitmee_erp::ErpResult<serde_json::Value>,
    endpoint: String,
    token: String,
) {
    let voucher = |response: &serde_json::Value| {
        response["voucher_no"].as_str().filter(|name| !name.is_empty()).map(str::to_owned)
    };
    if !state.finish_counter_submission(id, result.as_ref().is_ok_and(|response| voucher(response).is_some())) {
        return;
    }
    app.set_counter_submit_busy(false);
    app.set_counter_sale_review(false);
    app.set_counter_transfer_review(false);
    refresh_voucher(app, state);
    resume_counter_after_submit(app, state);
    let response = match result {
        Ok(response) => response,
        Err(error) => {
            let _ = frappe_core::sale_posting::save_counter_recovery(state);
            app.set_status_text(khitmee_erp::friendly_message(error.as_ref()).into());
            return;
        }
    };
    let Some(voucher_no) = voucher(&response) else {
        let _ = frappe_core::sale_posting::save_counter_recovery(state);
        app.set_status_text("ERPNext did not confirm a posted voucher.".into());
        return;
    };
    if let Some(payload) = response.get("receipt_payload") {
        state.pending_counter_prints.push_back(PendingCounterPrint {
            voucher_no: voucher_no.clone(), endpoint, token, payload: payload.clone(), attempted: false,
        });
        let _ = frappe_core::sale_posting::save_counter_recovery(state);
        if app.get_counter_print_busy() {
            app.set_status_text(format!("Submitted {voucher_no} — receipt queued.").into());
        } else {
            start_counter_print(app, state, &voucher_no);
        }
    } else {
        let _ = frappe_core::sale_posting::save_counter_recovery(state);
        app.set_status_text(format!("Submitted {voucher_no} — receipt payload missing.").into());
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
            let result = khitmee_erp::views::retry_when_busy(|| {
                client.sales_invoice_list(&filter, 0, limit, ascending)
            }).map(|rows| {
                (rows, khitmee_erp::views::retry_when_busy(|| client.sales_invoice_count(&filter)).ok())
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

fn clear_invoice_detail(app: &AppWindow, state: &mut PilotState) -> u64 {
    let generation = state.invalidate_invoice_detail();
    app.set_invoice_detail_name("".into());
    app.set_invoice_detail_customer_title("".into());
    app.set_invoice_detail_status("".into());
    app.set_invoice_detail_dirty(false);
    app.set_invoice_item_lookup_busy(false);
    app.set_invoice_detail_write_busy(state.invoice_detail_write_pending());
    app.set_invoice_detail_items(slint_model(Vec::new()));
    app.set_invoice_detail_fields(slint_model(Vec::new()));
    app.set_invoice_detail_editing_index(-1);
    app.set_invoice_detail_item_selected(false);
    app.set_invoice_detail_show_currency(false);
    app.set_invoice_detail_error_text("".into());
    app.set_invoice_detail_validation_title("".into());
    app.set_invoice_detail_validation_text("".into());
    app.set_invoice_detail_confirm_text("".into());
    generation
}

fn refresh_invoice_detail(app: &AppWindow, state: &mut PilotState, invoice_name: &str) {
    let Some(client) = state.erp_client.clone() else { return };
    let invoice_name = invoice_name.to_owned();
    state.invoice_detail_name.clone_from(&invoice_name);
    let generation = clear_invoice_detail(app, state);
    app.set_shell_busy(true);
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let defaults = client.system_defaults();
            let result = (|| {
                let name = if invoice_name.is_empty() {
                    let rows = khitmee_erp::views::retry_when_busy(|| client.sales_invoice_list("", 0, 1, false))?;
                    parse_invoice_rows(&rows)
                        .into_iter()
                        .next()
                        .map(|invoice| invoice.name)
                        .ok_or_else(|| khitmee_erp::ErpError("No Sales Invoice was found".into()))?
                } else {
                    invoice_name
                };
                let doc = khitmee_erp::views::retry_when_busy(|| client.sales_invoice_detail(&name))?;
                Ok((name, doc))
            })();
            (defaults, result)
        },
        move |app, (defaults, result)| {
            PILOT_STATE.with(|slot| {
                let slot = slot.borrow();
                let Some(state) = slot.as_ref() else { return };
                let mut state = state.borrow_mut();
                if !state.is_current_invoice_load(app.get_current_screen(), generation) {
                    return;
                }
                app.set_shell_busy(false);
                state.sysdefaults = defaults;
                match result {
                    Ok((name, doc)) => {
                        state.invoice_detail_name = name.clone();
                        app.set_invoice_detail_write_busy(state.invoice_detail_write_pending());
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
    result: Result<serde_json::Value, String>,
) {
    let Some(state) = PILOT_STATE.with(|slot| slot.borrow().clone()) else {
        return;
    };
    if !state.borrow().customer_search_generation.is_current(token) {
        return;
    }
    let Ok(result) = result else {
        return;
    };
    let mut state_ref = state.borrow_mut();
    for row in result.get("customers").and_then(|rows| rows.as_array()).into_iter().flatten() {
        let Some(value) = row.get("name").and_then(|value| value.as_str()) else {
            continue;
        };
        if let Some(currency) = row.get("default_currency").and_then(|value| value.as_str()).filter(|value| !value.is_empty()) {
            state_ref.customer_currencies.insert(value.to_owned(), currency.to_owned());
        }
        if value.trim().is_empty()
            || state_ref.customers.iter().any(|(_, existing_value)| existing_value == value)
        {
            continue;
        }
        let mut label = row.get("customer_name").and_then(|value| value.as_str()).unwrap_or(value).to_owned();
        if state_ref
            .customers
            .iter()
            .any(|(existing, existing_value)| existing == &label && existing_value != value)
        {
            label = format!("{} ({})", label, value);
        }
        state_ref.customers.push((label, value.to_owned()));
    }
    let query = app.get_customer_filter_text().to_string();
    app.set_customer_options(label_model(&filter_customer_rows(&state_ref.customers, &query)));
}

struct LifecycleContext {
    app: slint::Weak<AppWindow>,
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
        let Some(app) = context.app.upgrade() else { return };
        focus(app.window());
        let Some(path) = path else { return };
        if path == SETTINGS_ROUTE {
            open_settings(&app, &context.desk);
        } else {
            frappe_core::integration::open_desk_path(
                &app, &mut context.state.borrow_mut(), &mut context.desk.borrow_mut(), path,
            );
        }
    });
}

#[cfg(test)]
thread_local! {
    // Let the headless harness exercise bindings installed by main itself.
    static AFTER_CALLBACK_BINDINGS: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

fn main() -> Result<(), slint::PlatformError> {
    let main_entered = std::time::Instant::now();
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--warmup")) && args.next().is_none() {
        return Ok(());
    }
    let process_age = env::var_os("KHITMEE_PERF_TRACE")
        .map(|_| crate::runtime::perf_trace::process_age())
        .unwrap_or_default();
    if env::var_os("SLINT_BACKEND").is_none() {
        env::set_var("SLINT_BACKEND", "software");
    }
    #[cfg(not(test))]
    let args = env::args().skip(1);
    #[cfg(test)]
    let args = std::iter::empty();
    let launch_args = crate::app_state::parse_launch_args(args)
        .unwrap_or_else(|error| {
            eprintln!("khitmee-desktop: {error}");
            std::process::exit(2);
        });
    // Automated runs (Slint MCP E2E/verifier probes, or an explicit opt-out) must not hand their
    // launch to the owner's running window, nor read/overwrite the owner's persisted state.
    let automation_instance = env::var_os("SLINT_MCP_PORT").is_some()
        || env::var_os("KHITMEE_ALLOW_MULTIPLE_INSTANCES").is_some();
    let desktop_state_path = match env::var_os("KHITMEE_STATE_DIR") {
        Some(dir) => std::path::PathBuf::from(dir).join("desktop-state.json"),
        None if automation_instance => env::temp_dir()
            .join(format!("khitmee-automation-{}", std::process::id()))
            .join("desktop-state.json"),
        None => crate::app_state::default_state_path(),
    };
    let primary_instance = if automation_instance {
        None
    } else {
        match crate::app_state::acquire_single_instance(&desktop_state_path, launch_args.route.as_deref())
            .map_err(|error| slint::PlatformError::Other(format!("Khitmee instance unavailable: {error}")))?
        {
            crate::app_state::InstanceAcquisition::Primary(primary) => Some(primary),
            crate::app_state::InstanceAcquisition::Secondary => return Ok(()),
        }
    };
    let session_store = app_state::session_store(&desktop_state_path, automation_instance);
    let persisted_state = crate::app_state::load_state(&desktop_state_path).ok();
    let desktop_state = persisted_state.clone().unwrap_or_default();
    let show_initial_settings = launch_args.route.as_deref() == Some(SETTINGS_ROUTE);
    let requested_path = launch_args.route.as_deref()
        .filter(|path| *path != SETTINGS_ROUTE)
        .or_else(|| persisted_state.as_ref().map(|state| state.last_route.as_str()));
    let restore_path = requested_path.unwrap_or("/app");
    let requested_path = requested_path.filter(|_| env::var_os("KHITMEE_INITIAL_SCREEN").is_none());
    let route_tables = desktop_state.route_tables();
    if let Some(route) = requested_path.and_then(|path| app_state::route_from_frappe_path(path, &route_tables)) {
        // Bootstrap only needs the screen. Authentication resolves the original path
        // against the live Desk registry before requesting any route data.
        env::set_var("KHITMEE_INITIAL_SCREEN", route.screen_id().to_string());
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
        && should_preload_counter_data(
        initial_screen.as_deref(),
        env::var("KHITMEE_ERP_WAREHOUSE").is_ok(),
    );
    let (stored_rows, invoice_seed_rows) = if preload_counter_data {
        (
            load_catalog(catalog_rows)
                .unwrap_or_else(|error| panic!("open the encrypted catalog store: {error}")),
            fixture_invoices(invoice_rows),
        )
    } else {
        (Vec::new(), Vec::new())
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
        counter_boot_pending: None,
        counter_boot_mode: None,
        counter_draft_mode: None,
        counter_boot_generation: Default::default(),
        invoice_generation: Default::default(),
        counter_submit_generation: Default::default(),
        counter_print_generation: Default::default(),
        counter_submission: None,
        pending_sale: None,
        pending_transfer: None,
        corrects_sale: None,
        pending_counter_prints: Default::default(),
        counter_recovery_owner: None,
        close_warned_at: None,
        invoice_filter: String::new(),
        invoice_limit: 20,
        invoice_sort_ascending: false,
        invoice_detail_name: env::var("KHITMEE_INVOICE_NAME").unwrap_or_default().trim().to_owned(),
        client_voucher_id: new_client_voucher_id(),
        warehouses,
        customers,
        customer_currencies: HashMap::new(),
        warehouse_companies: HashMap::new(),
        sale_term_settings: Default::default(),
        payment_modes,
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
        invoice_write_session: Default::default(),
        pending_invoice_writes: Default::default(),
        invoice_detail_editing_index: -1,
        invoice_item_lookup_pending: false,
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
        desk_loads: Default::default(),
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
        frappe_list_preferences_doctype: String::new(),
        frappe_list_saved_filters: None,
        frappe_list_layout_columns: None,
        frappe_list_group_by_fields: HashMap::new(),
        frappe_list_route_filters: None,
        frappe_sort_field: String::new(),
        frappe_sort_ascending: false,
        frappe_active_tab: 0,
        frappe_section_overrides: HashMap::new(),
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
    let after_first_frame = Rc::new(RefCell::new(None::<Box<dyn FnOnce()>>));
    crate::runtime::perf_trace::install(app.window(), main_entered, process_age)
        .map_err(|error| slint::PlatformError::Other(format!("Cannot open perf trace: {error}")))?;
    {
        use slint::winit_030::{
            winit::event::{ElementState, MouseButton, WindowEvent},
            EventResult, WinitWindowAccessor,
        };

        let app_handle = app.as_weak();
        let after_first_frame = after_first_frame.clone();
        app.window().on_winit_window_event(move |_, event| {
            if matches!(event, WindowEvent::RedrawRequested) {
                crate::runtime::perf_trace::software_redraw();
                if let Some(startup) = after_first_frame.borrow_mut().take() {
                    slint::Timer::single_shot(std::time::Duration::ZERO, startup);
                }
            }
            if let WindowEvent::KeyboardInput { event, .. } = event {
                if event.state == ElementState::Pressed
                    && app_handle.upgrade().is_some_and(|app| app.get_awesomebar_open())
                {
                    if let Some(text) = &event.text {
                        crate::runtime::perf_trace::key_pressed(text);
                    }
                }
            }
            let WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button,
                ..
            } = event
            else {
                return EventResult::Propagate;
            };
            let Some(app) = app_handle.upgrade().filter(|app| app.get_shell_visible()) else {
                return EventResult::Propagate;
            };
            match button {
                MouseButton::Back => app.invoke_shell_navigate_back(),
                MouseButton::Forward => app.invoke_shell_navigate_forward(),
                _ => return EventResult::Propagate,
            }
            EventResult::PreventDefault
        });
    }
    crate::runtime::services::alerts::install(&app);
    app.set_shell_sidebar_collapsed(desktop_state.sidebar_collapsed);
    app_state::desktop_ui::restore_window(app.window(), &desktop_state.window);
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
    let desk = Rc::new(RefCell::new(FullDeskControllers::new(
        env_auth.server_url.as_deref().unwrap_or_default(),
        session_store.clone(),
    )));
    {
        let mut desk = desk.borrow_mut();
        desk.pending_desk_path = requested_path.map(str::to_owned);
        desk.saved_route_tables = route_tables;
        desk.restore_sidebar_sections(desktop_state.sidebar_sections.clone());
    }
    let theme = match desktop_state.theme.as_str() {
        "dark" => Some(true),
        "light" => Some(false),
        _ => None,
    };
    if let Some(theme) = theme {
        desk.borrow_mut().workspace.restore_dark_mode(theme);
    }
    app.global::<Theme>().set_dark(desk.borrow().workspace.dark_mode());
    app.global::<DateText>().on_parts(|text| {
        use chrono::Datelike;
        let date = chrono::NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d")
            .unwrap_or_else(|_| chrono::Local::now().date_naive());
        slint::ModelRc::new(slint::VecModel::from(vec![date.year(), date.month() as i32, date.day() as i32]))
    });
    PILOT_STATE.with(|slot| *slot.borrow_mut() = Some(state.clone()));
    let (initial_screen, auto_login_pending) = resolve_initial_screen_and_bootstrap(&app, &state, &desk);
    let initial_route = desk.borrow().router.current().clone();
    let saved_session_pending = initial_screen == 8 && !env_auth.has_complete_credentials();
    if auto_login_pending || saved_session_pending {
        app.set_startup_connecting(true);
        apply_router_route(&app, &Route::Home { workspace: String::new() }, false, false);
    } else {
        apply_router_route(&app, &initial_route, false, false);
    }
    if let Route::Counter(screen) = initial_route {
        load_counter_route(&app, &mut state.borrow_mut(), &desk.borrow(), screen, false);
    }
    bind_full_desk_callbacks(&app, &state, &desk);
    if saved_session_pending {
        bind_saved_session_startup(&app, env_auth, restore_path.to_owned(), session_store);
    }
    LIFECYCLE_CONTEXT.with(|slot| {
        *slot.borrow_mut() = Some(LifecycleContext {
            app: app.as_weak(),
            state: state.clone(),
            desk: desk.clone(),
        });
    });
    if let Some(primary_instance) = primary_instance {
        primary_instance.start_listener(move |forwarded_path| {
            let _ = slint::invoke_from_event_loop(move || handle_forwarded_route(forwarded_path));
        });
    }
    // Async login restores its pending route with the authenticated client.
    // Starting these legacy loaders here can block the first window on a second login.
    let login_pending = auto_login_pending;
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
        refresh_frappe_form(&app, &mut state_ref, &document_name.unwrap_or_default());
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
        move |index| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .warehouses
                .get(index as usize)
                .cloned()
            {
                state.warehouse = value;
                #[cfg(feature = "encrypted-catalog")]
                refresh_context_catalog_async(&app, &mut state, &desk.borrow());
            }
        }
    });

    app.on_customer_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |label| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            if let Some((_, value)) = state
                .customers
                .iter()
                .find(|(candidate, _)| candidate == label.as_str())
                .cloned()
            {
                state.customer = value;
                state.customer_search_generation.bump();
                app.set_customer_options(label_model(&state.customers));
                #[cfg(feature = "encrypted-catalog")]
                refresh_context_catalog_async(&app, &mut state, &desk.borrow());
            }
        }
    });

    app.on_customer_filter_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |filter| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let query = filter.trim().to_owned();
            let token = {
                let mut state_ref = state.borrow_mut();
                state_ref.customer.clear();
                sync_counter_submit_ready(&app, &state_ref);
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
                        .get_method(
                            "khitmee_ops.api.search.search_customers",
                            &[("query", query.as_str()), ("start", "0")],
                        )
                        .map_err(|error| error.to_string())
                },
                move |app, result| {
                    apply_customer_search_result(&app, token, result);
                },
            );
        }
    });

    app.on_payment_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |label| {
            if counter_draft_locked(&app.unwrap()) {
                return;
            }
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
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            state.target_warehouse = state
                .warehouses
                .get(index.saturating_sub(1) as usize)
                .filter(|_| index > 0)
                .map(|(_, value)| value.clone())
                .unwrap_or_default();
            sync_counter_submit_ready(&app, &state);
        }
    });

    app.on_transfer_mode_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |label| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            state.transfer_mode = match label.as_str() {
                "Dispatch to transit" => "dispatch".into(),
                "Receive from transit" => "receive".into(),
                _ => "direct".into(),
            };
            sync_counter_submit_ready(&app, &state);
        }
    });

    app.on_outgoing_stock_entry_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |text| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            state.outgoing_stock_entry = text.to_string();
            sync_counter_submit_ready(&app, &state);
        }
    });

    app.on_search_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |term| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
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
            if counter_draft_locked(&app) {
                return;
            }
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
                load_transfer_rates(&app, &mut state);
            }
        }
    });

    app.on_choose_item({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            app.set_search_open(false);
            if let Some(item) = state.by_code.get(code.as_str()).cloned() {
                add_item_to_draft(&mut state, item);
            } else {
                app.set_status_text("Item no longer exists in the local catalog snapshot".into());
            }
            refresh_voucher(&app, &state);
            load_transfer_rates(&app, &mut state);
        }
    });

    app.on_remove_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            let Some(lines) = state.counter_lines_mut() else { return };
            lines.retain(|line| line.item.item_code != code.as_str());
            refresh_voucher(&app, &state);
        }
    });

    app.on_increase_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            let Some(lines) = state.counter_lines_mut() else { return };
            if let Some(line) = lines
                .iter_mut()
                .find(|line| line.item.item_code == code.as_str())
            {
                line.qty = ((line.qty + 1.0) * 10_000.0).round() / 10_000.0;
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_decrease_line({
        let app = app.as_weak();
        let state = state.clone();
        move |code| {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            let Some(lines) = state.counter_lines_mut() else { return };
            if let Some(position) = lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let next = ((lines[position].qty - 1.0) * 10_000.0).round() / 10_000.0;
                if next <= 0.0 {
                    lines.remove(position);
                } else {
                    lines[position].qty = next;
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
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            let Some(lines) = state.counter_lines_mut() else { return };
            if let Some(position) = lines
                .iter()
                .position(|line| line.item.item_code == code.as_str())
            {
                let Some(next) = edited_quantity(value.as_str()) else {
                    refresh_voucher(&app, &state);
                    return;
                };
                if next == 0.0 {
                    lines.remove(position);
                } else {
                    lines[position].qty = next;
                }
            }
            refresh_voucher(&app, &state);
        }
    });

    app.on_clear_lines({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            if counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            if state.counter_draft_locked() {
                return;
            }
            state.clear_counter_lines();
            refresh_voucher(&app, &state);
        }
    });

    app.on_print_format_selected({
        let app = app.as_weak();
        let state = state.clone();
        move |value| {
            if counter_draft_locked(&app.unwrap()) {
                return;
            }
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

    app.on_retry_counter_load({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            if app.get_counter_load_error().is_empty() || counter_draft_locked(&app) {
                return;
            }
            let mut state = state.borrow_mut();
            if state.counter_boot_mode == Some("transfer") && app.get_current_screen() == 1 {
                load_transfer_rates(&app, &mut state);
            } else {
                load_counter_route(&app, &mut state, &desk.borrow(), app.get_current_screen(), true);
            }
        }
    });

    app.on_retry_counter_print({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            if counter_draft_locked(&app) || app.get_counter_print_busy() {
                return;
            }
            let mut state = state.borrow_mut();
            if let Some(receipt) = state.pending_counter_prints.iter().find(|receipt| receipt.attempted) {
                let voucher_no = receipt.voucher_no.clone();
                start_counter_print(&app, &mut state, &voucher_no);
            }
        }
    });

    app.on_submit_print({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            if app.get_counter_sale_review() && counter_mode(app.get_current_screen()) == Some("sales") {
                frappe_core::sale_posting::check_sale_now(&app, &state.borrow());
                return;
            }
            if app.get_counter_transfer_review() && counter_mode(app.get_current_screen()) == Some("transfer") {
                let pending = state.borrow().pending_transfer.clone();
                let client = state.borrow().erp_client.clone();
                if let (Some(transfer), Some(client)) = (pending, client) {
                    let generation = state.borrow().counter_submit_generation.bump();
                    app.set_counter_transfer_review(false);
                    app.set_counter_submit_busy(true);
                    app.set_status_text("Retrying pending transfer…".into());
                    let (endpoint, token) = transfer.print.clone();
                    let client_voucher_id = transfer.client_voucher_id.clone();
                    let warehouse = transfer.warehouse.clone();
                    let target_warehouse = transfer.target_warehouse.clone();
                    let transfer_mode = transfer.transfer_mode.clone();
                    let outgoing_stock_entry = transfer.outgoing_stock_entry.clone();
                    let items = transfer.items.clone();
                    let print_format = transfer.print_format.clone();
                    crate::runtime::spawn_erp(
                        app.as_weak(),
                        move || {
                            let result = client.submit_transfer(
                                &client_voucher_id, &warehouse, &target_warehouse, &transfer_mode,
                                (!outgoing_stock_entry.trim().is_empty()).then_some(outgoing_stock_entry.trim()),
                                &items, &print_format,
                            );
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
                                match result {
                                    Ok(response) => {
                                        state.pending_transfer = None;
                                        finish_counter_post(&app, &mut state, &client_voucher_id, Ok(response), endpoint, token);
                                    }
                                    Err(error) if frappe_core::sale_posting::is_uncertain_transfer_error(error.as_ref()) => {
                                        let _ = frappe_core::sale_posting::save_counter_recovery(&state);
                                        app.set_counter_submit_busy(false);
                                        app.set_counter_transfer_review(true);
                                        app.set_status_text(
                                            format!(
                                                "Transfer {} still unconfirmed ({}). Click Retry Transfer to replay safely.",
                                                client_voucher_id,
                                                khitmee_erp::friendly_message(error.as_ref())
                                            )
                                            .into(),
                                        );
                                    }
                                    Err(error) => {
                                        if frappe_core::sale_posting::is_transfer_idempotency_conflict(error.as_ref()) {
                                            state.client_voucher_id = new_client_voucher_id();
                                        }
                                        state.pending_transfer = None;
                                        finish_counter_post(&app, &mut state, &client_voucher_id, Err(error), String::new(), String::new());
                                    }
                                }
                            });
                        },
                    );
                    return;
                }
            }
            if counter_draft_locked(&app) {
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
            let Some(mode) = counter_mode(app.get_current_screen()) else { return };
            let sales_mode = mode == "sales";
            let (items, warehouse, customer, target_warehouse, transfer_mode, outgoing_stock_entry, price_list, payment_mode, print_format) = {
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
            let Some(client_voucher_id) = state.borrow_mut().start_counter_submission(mode) else {
                app.set_status_text("Check the item catalog before submitting.".into());
                return;
            };
            let generation = state.borrow().counter_submit_generation.bump();
            let (endpoint, token) = {
                let state = state.borrow();
                (state.print_endpoint.clone(), state.print_token.clone())
            };
            app.set_counter_submit_busy(true);
            app.set_status_text("Submitting voucher…".into());
            if sales_mode {
                let mut state = state.borrow_mut();
                let sale_terms = state.counter_sale_terms();
                let submission = khitmee_erp::counter_sale::SaleSubmission::new(
                    &client_voucher_id, &warehouse, &customer, &price_list, &items,
                    (!payment_mode.is_empty()).then_some(payment_mode.as_str()), &print_format,
                    state.corrects_sale.as_deref(), &sale_terms,
                );
                frappe_core::sale_posting::start_sale(&app, &mut state, client, submission, (endpoint, token), generation);
                return;
            }
            {
                let mut state_ref = state.borrow_mut();
                state_ref.counter_recovery_owner = Some((
                    client.base_url().to_owned(),
                    client.username().to_owned(),
                ));
                state_ref.pending_transfer = Some(frappe_core::sale_posting::PendingTransfer {
                    client_voucher_id: client_voucher_id.clone(),
                    warehouse: warehouse.clone(),
                    target_warehouse: target_warehouse.clone(),
                    transfer_mode: transfer_mode.clone(),
                    outgoing_stock_entry: outgoing_stock_entry.clone(),
                    items: items.clone(),
                    print_format: print_format.clone(),
                    print: (endpoint.clone(), token.clone()),
                });
                if let Err(err) = frappe_core::sale_posting::save_counter_recovery(&state_ref) {
                    state_ref.pending_transfer = None;
                    let _ = state_ref.finish_counter_submission(&client_voucher_id, false);
                    app.set_counter_submit_busy(false);
                    app.set_counter_transfer_review(false);
                    app.set_status_text(
                        format!("Cannot save local recovery journal ({err}). Check disk space before submitting.").into(),
                    );
                    return;
                }
            }
            crate::runtime::spawn_erp(
                app.as_weak(),
                move || {
                    let result = client.submit_transfer(
                        &client_voucher_id, &warehouse, &target_warehouse, &transfer_mode,
                        (!outgoing_stock_entry.trim().is_empty()).then_some(outgoing_stock_entry.trim()),
                        &items, &print_format,
                    );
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
                        match result {
                            Ok(response) => {
                                state.pending_transfer = None;
                                finish_counter_post(&app, &mut state, &client_voucher_id, Ok(response), endpoint, token);
                            }
                            Err(error) if frappe_core::sale_posting::is_uncertain_transfer_error(error.as_ref()) => {
                                let _ = frappe_core::sale_posting::save_counter_recovery(&state);
                                app.set_counter_submit_busy(false);
                                app.set_counter_transfer_review(true);
                                app.set_status_text(
                                    format!(
                                        "Transfer {} unconfirmed ({}). Click Retry Transfer to replay safely.",
                                        client_voucher_id,
                                        khitmee_erp::friendly_message(error.as_ref())
                                    )
                                    .into(),
                                );
                            }
                            Err(error) => {
                                if frappe_core::sale_posting::is_transfer_idempotency_conflict(error.as_ref()) {
                                    state.client_voucher_id = new_client_voucher_id();
                                }
                                state.pending_transfer = None;
                                finish_counter_post(&app, &mut state, &client_voucher_id, Err(error), String::new(), String::new());
                            }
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
            if desk_ref.router.current() == &Route::Counter(3) {
                load_counter_route(&app, &mut state, &desk_ref, 3, false);
            } else {
                navigate_route(&app, &mut state, &mut desk_ref, Route::Counter(3));
            }
        }
    });

    app.on_invoice_detail_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |label, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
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
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            open_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_qty_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            edit_invoice_detail_item(&app, &mut state, index, "qty", value.as_str());
        }
    });

    app.on_invoice_detail_item_rate_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            edit_invoice_detail_item(&app, &mut state, index, "rate", value.as_str());
        }
    });

    app.on_invoice_detail_item_code_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |index, value| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            lookup_invoice_detail_item(&app, &mut state, index, value.trim());
        }
    });

    app.on_invoice_detail_item_add({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            add_invoice_detail_item(&app, &mut state);
        }
    });

    app.on_invoice_detail_item_select({
        let app = app.as_weak();
        let state = state.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            select_invoice_detail_item(&app, &mut state, index);
        }
    });

    app.on_invoice_detail_item_delete({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            delete_invoice_detail_items(&app, &mut state);
        }
    });

    app.on_invoice_detail_cancel({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let state = state.borrow();
            if !state.invoice_detail_can_cancel(app.get_current_screen()) {
                return;
            }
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
            if !state.invoice_detail_can_cancel(app.get_current_screen()) {
                return;
            }
            confirm_cancel_invoice_detail(&app, &mut state);
        }
    });

    app.on_invoice_detail_save({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
            save_invoice_detail(&app, &mut state, false);
        }
    });

    app.on_invoice_detail_submit({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            if !state.invoice_detail_can_edit(app.get_current_screen()) {
                return;
            }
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
            state.frappe_limit = state.frappe_page_size;
            app.set_frappe_list_scroll_y(0.0);
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_filter_field_edited({
        let app = app.as_weak();
        let state = state.clone();
        move |key, text| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            // An empty edit explicitly clears the matching saved filter.
            state.frappe_filters.insert(key.to_string(), text.to_string());
            state.frappe_limit = state.frappe_page_size;
            app.set_frappe_list_scroll_y(0.0);
            frappe_core::list::save_list_preferences(&app, &mut state, frappe_core::list::ListPreferenceChange::Filters);
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_clear_filters({
        let app = app.as_weak();
        let state = state.clone();
        move || frappe_core::list::clear_list_filters(&app.unwrap(), &mut state.borrow_mut())
    });

    app.on_frappe_change_sort({
        let app = app.as_weak();
        let state = state.clone();
        move |field| frappe_core::list::change_list_sort(&app.unwrap(), &mut state.borrow_mut(), field.as_str())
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
            frappe_core::list::save_list_preferences(&app, &mut state, frappe_core::list::ListPreferenceChange::Sort);
            app.set_frappe_list_scroll_y(0.0);
            refresh_frappe_list(&app, &mut state);
        }
    });

    app.on_frappe_tab_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |index| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            state.frappe_active_tab = index as usize;
            repaint_frappe_form(&app, &mut state);
            frappe_core::form::show_party_overview(&app, &mut state);
            let tab_label = app.get_frappe_form_tabs().row_data(index as usize).map(|tab| tab.label.to_string());
            if let Some(label) = tab_label {
                frappe_core::form::load_party_item_panels(&app, &mut state, &label);
                frappe_core::form::load_item_stock_panel(&app, &state, &desk.borrow(), &label);
                frappe_core::form::load_item_price_panel(&app, &mut state, &desk.borrow(), &label);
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
            if frappe_core::integration::payment_reconciliation::edit_header(
                &app, &mut state, &desk.borrow(), key.as_str(), &fieldtype, value.as_str(),
            ) {
                return;
            }
            if crate::frappe_core::integration::exchange_rate_revaluation::edit_header(
                &app, &mut state, key.as_str(), &fieldtype, value.as_str(),
            ) {
                return;
            }
            if crate::frappe_core::integration::desk_writes::edit_transaction_header(
                &app, &state, &desk.borrow(), key.as_str(), &fieldtype, value.as_str(),
            ) {
                return;
            }
            if !edit_frappe_form_field(&app, &mut state, key.as_str(), &fieldtype, value.as_str()) {
                return;
            }
            if fieldtype == "Check" || (doctype == "Item" && matches!(key.as_str(), "item_code" | "stock_uom" | "variant_based_on")) {
                render_frappe_form(&app, &mut state, true);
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
            crate::frappe_core::integration::desk_writes::open_entry(
                &app, &mut state, &mut desk.borrow_mut(), doctype, None,
            );
        }
    });

    app.on_frappe_primary_action({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move || {
            let app = app.unwrap();
            if app.get_frappe_show_primary_action() {
                save_frappe_form(&app, &mut state.borrow_mut(), &mut desk.borrow_mut());
            }
        }
    });

    app.on_frappe_open_row({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |name| {
            frappe_core::integration::open_frappe_list_document(
                &app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(), name,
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
            app.set_frappe_list_scroll_y(0.0);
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

    app.on_frappe_tree_search_edited({
        let app = app.as_weak();
        let state = state.clone();
        move || frappe_core::tree::edit_frappe_tree_search(&app.unwrap(), &mut state.borrow_mut())
    });

    app.on_frappe_tree_include_disabled_changed({
        let app = app.as_weak();
        let state = state.clone();
        move || {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            frappe_core::tree::reset_frappe_tree_search(&app, &mut state);
            refresh_frappe_list(&app, &mut state);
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
        move |expand| {
            frappe_core::list::expand_frappe_tree(&app.unwrap(), &mut state.borrow_mut(), expand);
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
            state.frappe_form_dirty = false;
            let doctype = active_frappe_doctype(&state).to_owned();
            let mut desk_ref = desk.borrow_mut();
            frappe_core::integration::navigate_and_load(
                &app, &mut state, &mut desk_ref, Route::Form { doctype, name: name.to_string() },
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
                {
                    let mut state_ref = state.borrow_mut();
                    let has_pending_work = state_ref.pending_sale.is_some()
                        || state_ref.pending_transfer.is_some()
                        || state_ref.counter_submission_pending()
                        || !state_ref.pending_counter_prints.is_empty();
                    if has_pending_work {
                        let save_result = frappe_core::sale_posting::save_counter_recovery(&state_ref);
                        let now = std::time::Instant::now();
                        let recently_warned = state_ref
                            .close_warned_at
                            .is_some_and(|at| now.saturating_duration_since(at) < std::time::Duration::from_secs(5));
                        if !recently_warned {
                            state_ref.close_warned_at = Some(now);
                            let warning = match save_result {
                                Ok(()) => "Pending sale or unprinted receipt in progress — wait or click Close again to exit (recovery saved).".to_owned(),
                                Err(err) => format!("Pending sale or receipt in progress and recovery could NOT be saved ({err}) — wait before closing."),
                            };
                            app.set_status_text(warning.into());
                            return CloseRequestResponse::KeepWindowShown;
                        }
                    }
                    state_ref.close_warned_at = None;
                }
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
                    last_route: desk.pending_desk_path.clone()
                        .filter(|_| matches!(route, Route::Login))
                        .or_else(|| last_route.map(|route| desk.path_with_sidebar(route)))
                        .unwrap_or_else(|| restore_path.clone()),
                    window: crate::app_state::WindowState {
                        width: size.width.max(1024),
                        height: size.height.max(680),
                        x: Some(position.x),
                        y: Some(position.y),
                        maximized: app.window().is_maximized(),
                    },
                    sidebar_collapsed: app.get_shell_sidebar_collapsed(),
                    sidebar_sections: desk.sidebar_sections().clone(),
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

    *after_first_frame.borrow_mut() = Some(Box::new({
        let app = app.as_weak();
        let desk = desk.clone();
        move || {
            let Some(app) = app.upgrade() else { return };
            if saved_session_pending {
                app.invoke_startup_retry();
            } else if auto_login_pending {
                frappe_core::integration::start_automatic_login(&app, &desk);
            }
            if show_initial_settings && !saved_session_pending {
                open_settings(&app, &desk);
            }
        }
    }));
    #[cfg(test)]
    if let Some(test) = AFTER_CALLBACK_BINDINGS.with(|slot| slot.borrow_mut().take()) {
        test();
        return Ok(());
    }
    app.show()?;
    // Headless tape replay has no winit window or RedrawRequested event.
    if env::var("SLINT_BACKEND").is_ok_and(|backend| backend.starts_with("headless")) {
        if let Some(startup) = after_first_frame.borrow_mut().take() {
            slint::Timer::single_shot(std::time::Duration::ZERO, startup);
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
    fn form_dependencies_distinguish_drafts_from_saved_documents() {
        let depends = json!({"depends_on": "eval:!doc.__islocal && !doc.is_fixed_asset"});
        assert!(frappe_depends_visible(&depends, &json!({"docstatus": 0})));
        assert!(!frappe_depends_visible(&depends, &json!({"__islocal": 1, "docstatus": 0})));
        assert!(!frappe_depends_visible(&depends, &json!({"is_fixed_asset": 1, "docstatus": 0})));
    }

    #[test]
    fn form_visibility_respects_an_early_return_in_the_draft_branch() {
        let metadata = json!({"__js": r#"frappe.ui.form.on("Example", {
            refresh(frm) {
                if (frm.is_new()) {
                    frm.toggle_display("flag", false);
                    return;
                }
                frm.toggle_display("flag", true);
            }
        });"#});
        assert!(!frappe_form_js_hidden_fields(&metadata, None, &json!({}), None).contains("flag"));
        assert!(frappe_form_js_hidden_fields(&metadata, None, &json!({"__islocal": 1}), None).contains("flag"));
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
    fn list_hooks_parse_and_execute_metadata_formatters() {
        let meta = json!({"__list_js": r#"
            frappe.listview_settings['Example'] = {
                add_fields: ["status"],
                filters: [["enabled", "=", "1"]],
                formatters: {
                    status: function(value, doc) {
                        return {"Open": "green", "Closed": "grey"}[value];
                    }
                }
            };
        "#});

        let config = frappe_parse_list_js(&meta);
        assert_eq!(config.add_fields, vec!["status"]);
        assert_eq!(config.filters, vec![("enabled".to_owned(), "=".to_owned(), "1".to_owned())]);
        let formatter = config.formatters.get("status").expect("status formatter");
        assert_eq!(
            frappe_execute_list_formatter(formatter, Some(&json!("Open")), &json!({})),
            Some(json!("green"))
        );
        assert_eq!(
            frappe_execute_list_formatter(formatter, Some(&json!("Closed")), &json!({})),
            Some(json!("grey"))
        );
    }

    #[test]
    fn tab_visibility_hook_detects_supported_content() {
        let fields = vec![
            json!({"fieldtype": "Tab Break", "label": "Details"}),
            json!({"fieldtype": "Data", "fieldname": "visible_name"}),
        ];
        assert!(frappe_tab_has_visible_content(&fields, 0, &json!({}), None));

        let empty_tab = vec![
            json!({"fieldtype": "Tab Break", "label": "Details"}),
            json!({"fieldtype": "Data", "fieldname": "hidden_name", "hidden": 1}),
        ];
        assert!(!frappe_tab_has_visible_content(&empty_tab, 0, &json!({}), None));
    }

    #[test]
    fn tree_hooks_use_metadata_default_view_and_project_children() {
        use crate::frappe_core::slow_desk_test_support::SlowDesk;
        use std::time::Duration;

        fn reply(_route: &str) -> (&'static str, String) {
            (
                "application/json",
                json!({"message": [{"value": "Leaf", "title": "Leaf", "expandable": 0}]}).to_string(),
            )
        }

        let default_view = "Tree";
        let meta = json!({"default_view": default_view});
        assert!(frappe_meta_is_tree(&meta));
        assert!(frappe_meta_is_tree_view(&json!({}), &meta));

        let server = SlowDesk::new(Duration::ZERO, reply);
        let client = ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap();
        let is_root = true;
        let rows = frappe_tree_children(
            &client,
            "frappe.desk.treeview.get_children",
            "Account",
            "",
            "",
            is_root,
            false,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["value"], json!("Leaf"));

        let mut nodes = Vec::new();
        append_frappe_tree_nodes(
            &client,
            "frappe.desk.treeview.get_children",
            "Account",
            "",
            "",
            is_root,
            false,
            0,
            Some(&[]),
            &mut nodes,
        );
        assert_eq!(nodes.len(), 1);
        let projected = nodes
            .into_iter()
            .map(crate::frappe_core::tree::project_tree_node)
            .collect::<Vec<_>>();
        assert_eq!(projected.len(), 1);
        assert!(projected[0].is_root);
    }

    #[test]
    fn form_layout_hides_empty_read_only_fields_only_when_configured() {
        let meta = json!({"fields": [
            {"fieldtype": "Section Break", "label": "Details"},
            {"fieldtype": "Data", "fieldname": "empty_note", "label": "Empty Note", "read_only": 1}
        ]});
        let document = json!({"empty_note": ""});
        let hidden_fields = std::collections::HashSet::new();
        let read_only_fields = std::collections::HashSet::new();
        let hide_empty_read_only_fields = true;

        let hidden_layout = frappe_build_tab_layouts(
            &meta,
            &document,
            &[],
            false,
            hide_empty_read_only_fields,
            &hidden_fields,
            &read_only_fields,
        );
        assert!(hidden_layout[0].is_empty());

        let shown_layout = frappe_build_tab_layouts(
            &meta,
            &document,
            &[],
            false,
            !hide_empty_read_only_fields,
            &hidden_fields,
            &read_only_fields,
        );
        assert_eq!(shown_layout[0].len(), 1);
        assert_eq!(shown_layout[0][0].1[0][0]["fieldname"], json!("empty_note"));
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

    #[test]
    fn child_table_predicate_requires_every_row_to_match() {
        let expression = "doc.items.every((item) => !item.dn_detail)";
        assert!(frappe_eval_condition_expression(expression, &serde_json::json!({"items": []})));
        assert!(frappe_eval_condition_expression(expression, &serde_json::json!({"items": [{}, {"dn_detail": ""}]})));
        assert!(!frappe_eval_condition_expression(expression, &serde_json::json!({"items": [{}, {"dn_detail": "DN-ROW"}]})));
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
