use super::*;
use super::journal_entry;
use super::link_queries::FormLink;
use super::stock_entry;
use super::stock_selector;
use super::stock_warehouses;
use super::super::form::{frappe_child_table_multiple_add, set_edited_field};
use super::super::list::frappe_js_truthy;
use super::super::{transaction_defaults, transaction_triggers};
use super::super::transaction_totals::{calculate_transaction_totals, TransactionSettings};
use crate::frappe_report::export::ExportOutcome;
use crate::frappe_write::child_table::{
    add_child_row, child_row_count, delete_child_row, reorder_child_row, update_child_row_field,
};
use crate::frappe_write::state::GridLinkCell;
use crate::runtime::services::alerts::show_alert;
use khitmee_erp::write_path::{default_value_for_field, extract_doctype_meta, value_is_truthy};
use serde_json::Value;
use slint::Model;

pub(super) fn bind_dashboard(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    app.on_frappe_party_item_rule_search({
        let (app, state) = (app.as_weak(), state.clone());
        move |query| super::party_items::search_rules(&app.unwrap(), &mut state.borrow_mut(), &query)
    });
    app.on_frappe_dashboard_link({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |target, field, report| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if report {
                dispatch_navigation_target(&app, &mut state, &mut desk,
                    WorkspaceNavigationTarget::Report { report_name: target.to_string() });
                return;
            }
            let name = state.frappe_current_document.clone();
            let filters = if field.is_empty() || name.is_empty() { Vec::new() } else {
                vec![serde_json::json!([target.as_str(), field.as_str(), "=", name])]
            };
            open_filtered_list(&app, &mut state, &mut desk, target.as_str(), filters);
        }
    });
    app.on_frappe_party_overview_changed({
        let (app, state) = (app.as_weak(), state.clone());
        move |field, value| super::party_overview::change(&app.unwrap(), &mut state.borrow_mut(), &field, &value)
    });
    app.on_frappe_dashboard_create({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |target, field| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let mut desk = desk.borrow_mut();
            if matches!(field.as_str(), "party_overview" | "party_overview_pipeline" | "party_overview_create" | "party_overview_chart") {
                super::party_overview::navigate(&app, &mut state, &mut desk, &target, &field);
                return;
            }
            if super::party_items::panel_action(&app, &mut state, &mut desk, target.as_str(), field.as_str()) {
                return;
            }
            if target == "Stock Entry" && super::item_stock::invoke(&app, &mut state, &mut desk, &field) {
                return;
            }
            if super::item_prices::dashboard_action(&app, &mut state, &mut desk, &target, &field) {
                return;
            }
            if super::item_transactions::create(&app, &state, &desk, target.as_str())
                || super::page_head::create_from_transaction(&app, &mut state, &mut desk, target.as_str())
            {
                return;
            }
            let name = state.frappe_current_document.clone();
            let doctype = target.to_string();
            let mut draft = serde_json::json!({"doctype": doctype, "docstatus": 0});
            if !field.is_empty() && !name.is_empty() {
                let parent = active_frappe_doctype(&state);
                match (doctype.as_str(), field.as_str()) {
                    ("Address" | "Contact", "links") => {
                        draft["links"] = serde_json::json!([{"link_doctype": parent, "link_name": name}]);
                    }
                    ("Event", "event_participants") => {
                        draft["event_participants"] = serde_json::json!([{"reference_doctype": parent, "reference_docname": name}]);
                    }
                    ("Party Specific Item", "party") => {
                        draft["party_type"] = parent.into();
                        draft["party"] = name.into();
                    }
                    ("Quotation", "party_name") => {
                        draft["quotation_to"] = parent.into();
                        draft["party_name"] = name.into();
                    }
                    _ => draft[field.as_str()] = name.into(),
                }
            }
            open_new_form(&app, &mut state, &mut desk, doctype, Some(draft));
        }
    });
}

pub(super) fn grid_fields(state: &PilotState, key: &str) -> Option<(Value, Value)> {
    let doctype = active_frappe_doctype(state);
    let payload = state.frappe_metadata.get(doctype)?;
    let parent = extract_doctype_meta(payload, doctype)?;
    let mut table = frappe_fields(&parent).iter().find(|field|
        field["fieldname"].as_str() == Some(key)
            && matches!(field["fieldtype"].as_str(), Some("Table" | "Table MultiSelect"))
    )?.clone();
    if doctype == payment_reconciliation::DOCTYPE {
        table["cannot_add_rows"] = 1.into();
        table["cannot_delete_rows"] = 1.into();
    }
    let mut child = extract_doctype_meta(payload, table["options"].as_str()?)?;
    if let Some(doc) = &state.frappe_current_document_payload {
        if stock_warehouses::restrict_row_add(doc, key) {
            table["cannot_add_rows"] = 1.into();
        }
        journal_entry::account_fields(doc, key, &mut child);
    }
    if doctype == "Item" && key == "attributes" {
        let locked = state.frappe_current_document_payload.as_ref()
            .is_some_and(|doc| super::super::form::item_variant_attributes_locked(doc, key));
        if let Some(value) = child["fields"].as_array_mut().into_iter().flatten()
            .find(|field| field["fieldname"] == "attribute_value")
        {
            value["hidden"] = serde_json::json!(!locked);
        }
    }
    if doctype == "Item Variant Settings" && key == "fields" {
        if let Some(meta) = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.variant_settings_item_meta.as_ref()) {
            let doc = state.frappe_current_document_payload.as_ref()?;
            let options = super::item_variants::copy_field_options(meta, doc);
            if let Some(field) = child["fields"].as_array_mut().into_iter().flatten()
                .find(|field| field["fieldname"] == "field_name")
            {
                field["fieldtype"] = "Select".into();
                field["options"] = options.join("\n").into();
            }
        }
    }
    if doctype == "Stock Entry" && key == "items" {
        let transfer_qty_editable = state.desk_loads.form_extras.as_ref()
            .is_some_and(|extras| extras.stock_entry_transfer_qty_editable);
        for field in child["fields"].as_array_mut().into_iter().flatten() {
            match field["fieldname"].as_str() {
                Some("transfer_qty") => field["read_only"] = serde_json::json!(!transfer_qty_editable),
                Some("valuation_type") => field["options"] = "\nValuation Rate\nManual".into(),
                _ => {}
            }
        }
    }
    if doctype == "Stock Entry" && key == "additional_costs" {
        if let Some(currency) = state.frappe_current_document_payload.as_ref()
            .and_then(|doc| super::super::boot::frappe_company_currency(state.frappe_boot.as_ref(), doc))
        {
            child["__stock_company_currency"] = currency.into();
        }
    }
    Some((table, child))
}

pub(super) fn refresh_grid(app: &AppWindow, state: &mut PilotState) {
    state.frappe_form_dirty = true;
    let name = state.frappe_current_document.clone();
    refresh_frappe_form(app, state, &name);
}

fn grid_read_only(app: &AppWindow, doc: &Value, table: &Value) -> bool {
    let reconciliation_editable = doc["doctype"] == payment_reconciliation::DOCTYPE
        && app.get_frappe_child_tables().iter().any(|grid| grid.selectable_count > 0 && table["fieldname"] == grid.key.as_str());
    app.get_frappe_form_busy()
        || !app.get_frappe_show_primary_action() && !reconciliation_editable
        || doc["docstatus"].as_i64().unwrap_or(0) != 0
        || super::journal_actions::reversal_field_locked(doc, table["fieldname"].as_str().unwrap_or_default())
        || super::super::form::item_variant_attributes_locked(doc, table["fieldname"].as_str().unwrap_or_default())
        || value_is_truthy(table.get("read_only"))
}

pub(super) fn bind_grid(
    app: &AppWindow,
    state: &Rc<RefCell<PilotState>>,
    desk: &Rc<RefCell<FullDeskControllers>>,
) {
    app.on_frappe_grid_select({
        let app = app.as_weak();
        let state = state.clone();
        move |key, index, selected| {
            let app = app.unwrap();
            if app.get_frappe_form_busy() {
                return;
            }
            let rows = app.get_frappe_child_rows();
            let mut state = state.borrow_mut();
            for (position, mut row) in rows.iter().enumerate() {
                if row.table_key == key && row.selectable && (index == -1 || row.row_index == index) {
                    row.selected = selected;
                    if let Some(doc) = state.frappe_current_document_payload.as_mut().filter(|doc| doc["doctype"] == payment_reconciliation::DOCTYPE) {
                        doc[key.as_str()][row.row_index as usize]["__checked"] = i32::from(selected).into();
                    }
                    rows.set_row_data(position, row);
                }
            }
            let tables = app.get_frappe_child_tables();
            if let Some((position, mut table)) = tables.iter().enumerate()
                .find(|(_, table)| table.key == key)
            {
                table.selected_count = rows.iter()
                    .filter(|row| row.table_key == key && row.selected).count() as i32;
                tables.set_row_data(position, table);
            }
        }
    });
    app.on_frappe_grid_delete_selected({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some((table, _)) = grid_fields(&state, key.as_str()) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
            if grid_read_only(&app, doc, &table) || value_is_truthy(table.get("cannot_delete_rows")) {
                return;
            }
            let mut selected: Vec<_> = app.get_frappe_child_rows().iter()
                .filter(|row| row.table_key == key && row.selected)
                .filter_map(|row| usize::try_from(row.row_index).ok())
                .collect();
            selected.sort_unstable_by(|left, right| right.cmp(left));
            let mut changed = false;
            for index in selected {
                changed |= delete_child_row(doc, key.as_str(), index);
            }
            if changed && !refresh_tax_rows(&app, &mut state, key.as_str(), None)
                && !refresh_shipping_after_item_removal(&app, &mut state, &desk.borrow(), key.as_str())
            {
                refresh_revaluation_totals(&mut state, key.as_str());
                refresh_journal_totals(&mut state, key.as_str());
                refresh_grid(&app, &mut state);
            }
        }
    });
    app.on_frappe_grid_move({
        let app = app.as_weak();
        let state = state.clone();
        move |key, row, offset| {
            let app = app.unwrap();
            let Ok(row) = usize::try_from(row) else { return };
            let mut state = state.borrow_mut();
            let Some((table, _)) = grid_fields(&state, key.as_str()) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
            if grid_read_only(&app, doc, &table) {
                return;
            }
            let last = child_row_count(doc, key.as_str()).saturating_sub(1);
            let target = row.saturating_add_signed(offset as isize).min(last);
            if target != row && reorder_child_row(doc, key.as_str(), row, target) {
                refresh_grid(&app, &mut state);
            }
        }
    });
    app.on_frappe_grid_add({
        let app = app.as_weak();
        let state = state.clone();
        move |key| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return };
            let legacy_tracking = stock_entry::legacy_tracking_preferred(state.frappe_boot.as_ref());
            let PilotState { frappe_boot, frappe_current_document_payload, desk_loads, .. } = &mut *state;
            let Some(doc) = frappe_current_document_payload.as_mut() else { return };
            if grid_read_only(&app, doc, &table) || value_is_truthy(table.get("cannot_add_rows")) {
                return;
            }
            let index = add_child_row(doc, key.as_str(), table["options"].as_str().unwrap_or_default(), Some(&child));
            super::master_fields::initialize_child(doc, key.as_str(), index);
            material_request::initialize_row(doc, key.as_str(), index);
            if key == "accounts" && doc["doctype"] == "Journal Entry" {
                journal_entry::initialize_account(doc, index, frappe_boot.as_ref());
            } else if key == "items" && doc["doctype"] == "Stock Entry" {
                stock_warehouses::inherit_row_defaults(doc, index);
                stock_entry::inherit_tracking_preference(&mut doc["items"][index], legacy_tracking);
            }
            super::accounting_dimensions::copy_first_row(desk_loads.form_extras.as_ref(), doc, key.as_str(), index, &child);
            if key == "accounts" { refresh_journal_totals(&mut state, key.as_str()); }
            state.frappe_form_dirty = true;
            let name = state.frappe_current_document.clone();
            refresh_frappe_form(&app, &mut state, &name);
        }
    });
    app.on_frappe_grid_download({
        let state = state.clone();
        move |key| {
            let state = state.borrow();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
            if !value_is_truthy(table.get("allow_bulk_edit")) {
                return;
            }
            show_export_outcome(export_grid_csv(doc, key.as_str(), &table, &child));
        }
    });
    app.on_frappe_grid_bulk_add({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, upload, values| {
            let app = app.unwrap();
            let mut state = state.borrow_mut();
            let Some((table, child)) = grid_fields(&state, key.as_str()) else { return false };
            let Some(original) = state.frappe_current_document_payload.as_ref() else { return false };
            if grid_read_only(&app, original, &table) || value_is_truthy(table.get("cannot_add_rows")) {
                return false;
            }
            let parsed = if upload && value_is_truthy(table.get("allow_bulk_edit")) {
                parse_grid_csv(values.as_str(), &child)
            } else if !upload {
                let metadata = state.frappe_metadata.get(active_frappe_doctype(&state));
                match metadata.and_then(|metadata| frappe_child_table_multiple_add(metadata, &table)) {
                    Some((field, qty)) => Ok(values.lines().map(str::trim).filter(|value| !value.is_empty())
                        .map(|value| vec![(field.clone(), value.to_owned()), (qty.clone(), "1".to_owned())])
                        .collect()),
                    None => return false,
                }
            } else {
                return false;
            };
            let rows = match parsed {
                Ok(rows) if !rows.is_empty() => rows,
                Ok(_) => {
                    show_alert("Enter at least one row.", "red");
                    return false;
                }
                Err(error) => {
                    show_alert(error, "red");
                    return false;
                }
            };
            let mut draft = original.clone();
            let child_doctype = table["options"].as_str().unwrap_or_default();
            let fields = frappe_fields(&child);
            let legacy_tracking = stock_entry::legacy_tracking_preferred(state.frappe_boot.as_ref());
            remove_untouched_starter_row(&mut draft, key.as_str(), &child);
            let mut item_rows = Vec::new();
            for row in rows {
                let index = add_child_row(&mut draft, key.as_str(), child_doctype, Some(&child));
                super::master_fields::initialize_child(&mut draft, key.as_str(), index);
                material_request::initialize_row(&mut draft, key.as_str(), index);
                super::accounting_dimensions::copy_first_row(state.desk_loads.form_extras.as_ref(), &mut draft, key.as_str(), index, &child);
                if key == "items" && draft["doctype"] == "Stock Entry" {
                    stock_warehouses::inherit_row_defaults(&mut draft, index);
                    stock_entry::inherit_tracking_preference(&mut draft["items"][index], legacy_tracking);
                }
                for (field, value) in row {
                    let fieldtype = fields.iter().find(|definition| definition["fieldname"] == field.as_str())
                        .and_then(|definition| definition["fieldtype"].as_str()).unwrap_or_default();
                    update_child_row_field(&mut draft, key.as_str(), index, &field, &value, fieldtype);
                    if field == "item_code" && !value.is_empty() {
                        item_rows.push(index + 1);
                    }
                }
            }
            let stock_items = !upload && stock_entry::handles(&draft, key.as_str(), "item_code");
            if !item_rows.is_empty() && (stock_items || transaction_item_doctype(active_frappe_doctype(&state))) {
                let Some(client) = state.erp_client.clone() else { return false };
                let original = original.clone();
                let table_key = key.to_string();
                let defaults = state.sysdefaults.clone();
                let boot = state.frappe_boot.clone();
                let metadata = state.frappe_metadata.get(active_frappe_doctype(&state)).cloned();
                return spawn_form_operation(&app, &desk.borrow(), move || -> Result<Value, String> {
                    let settings = TransactionSettings {
                        defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
                    };
                    for row in item_rows {
                        if stock_items {
                            let precision = settings.precision(&draft);
                            stock_entry::edit_row(&client, &mut draft, row - 1, "item_code", &precision)?;
                            continue;
                        }
                        let preview = khitmee_erp::views::retry_when_busy(|| client.process_transaction_item(&draft, &table_key, row))
                            .map_err(|error| friendly_message(error.as_ref()))?;
                        if let Some(mut preview) = preview {
                            for key in ["__islocal", "__onload"] {
                                if let Some(value) = draft.get(key) {
                                    preview[key] = value.clone();
                                }
                            }
                            draft = preview;
                        }
                    }
                    Ok(draft)
                }, move |app, state, _, result| {
                    if state.frappe_current_document_payload.as_ref() != Some(&original) {
                        return;
                    }
                    match result {
                        Ok(doc) => {
                            state.frappe_current_document_payload = Some(doc);
                            refresh_grid(app, state);
                        }
                        Err(error) => show_alert(error, "red"),
                    }
                });
            } else {
                state.frappe_current_document_payload = Some(draft);
                refresh_grid(&app, &mut state);
            }
            true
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
                crate::frappe_core::boot::frappe_perpetual_inventory_enabled(state.frappe_boot.as_ref(), doc),
            );
            sync_write_dialogs_to_ui(&app, &desk);
        }
    });
    app.on_frappe_grid_edit({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |key, row, field, value| {
            let Ok(row) = usize::try_from(row) else { return };
            edit_grid_field(&app.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(),
                key.as_str(), row, field.as_str(), value.as_str());
        }
    });
    app.on_frappe_grid_link_search({
        let app = app.as_weak();
        let state = state.clone();
        let desk = desk.clone();
        move |table, index, field| {
            let app = app.unwrap();
            let Ok(index) = usize::try_from(index) else { return };
            let mut state = state.borrow_mut();
            let Some((table_meta, child)) = grid_fields(&state, table.as_str()) else { return };
            let Some(definition) = frappe_fields(&child).iter().find(|definition|
                definition["fieldname"].as_str() == Some(field.as_str())
            ) else { return };
            let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
            let Some(row) = doc[table.as_str()].as_array().and_then(|rows| rows.get(index)) else { return };
            if grid_read_only(&app, doc, &table_meta) || value_is_truthy(definition.get("read_only"))
                || definition["fieldtype"] != "Link" {
                return;
            }
            let cell = GridLinkCell {
                table: table.to_string(), index, name: row["name"].as_str().map(str::to_owned),
                revision: crate::frappe_write::child_table::child_rows_revision(),
            };
            let query = row[field.as_str()].as_str().unwrap_or_default().to_owned();
            let mut desk = desk.borrow_mut();
            if let Some(client) = active_client(&mut state, &desk) {
                start_link_search(&app, &mut desk, client, field.as_str(),
                    definition["label"].as_str().unwrap_or(field.as_str()),
                    definition["options"].as_str().unwrap_or_default(), &query, &state, Some(cell));
            }
        }
    });
}

pub(super) fn refresh_shipping_after_item_removal(
    app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, table: &str,
) -> bool {
    let doctype = active_frappe_doctype(state);
    if table != "items" || !transaction_item_doctype(doctype) {
        return false;
    }
    let (Some(client), Some(original)) = (
        state.erp_client.clone(),
        state.frappe_current_document_payload.as_ref()
            .filter(|doc| value_is_truthy(doc.get("shipping_rule"))).cloned(),
    ) else { return false };
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get(doctype).cloned();
    let mut edited = original.clone();
    state.frappe_form_dirty = true;
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        edited = calculate_transaction_totals(&edited, &settings)?;
        let warning = transaction_triggers::refresh_shipping_for_weight(Some(&client), &mut edited, &settings);
        Ok((edited, warning))
    }, move |app, state, _, result: Result<_, String>| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok((doc, warning)) => {
                state.frappe_current_document_payload = Some(doc);
                repaint_frappe_form(app, state);
                if let Some(message) = warning {
                    show_transaction_header_warning(app, "shipping_rule", &message);
                }
            }
            Err(error) => show_transaction_header_warning(app, "shipping_rule", &error),
        }
    });
    true
}

fn edit_grid_field(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    table_key: &str, row: usize, field: &str, value: &str,
) -> bool {
    let Some((table, child)) = grid_fields(state, table_key) else { return false };
    let Some(definition) = frappe_fields(&child).iter().find(|definition|
        definition["fieldname"].as_str() == Some(field)
    ) else { return false };
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return false };
    let was_inclusive = value_is_truthy(doc[table_key][row].get("included_in_print_rate"));
    let mapped_value = super::item_variants::variant_settings_value(doc, table_key, field, value);
    if grid_read_only(app, doc, &table) || value_is_truthy(definition.get("read_only"))
        || !update_child_row_field(doc, table_key, row, field, &mapped_value,
            definition["fieldtype"].as_str().unwrap_or_default())
    {
        return false;
    }
    doc["__unsaved"] = serde_json::json!(1);
    state.frappe_form_dirty = true;
    app.set_frappe_form_dirty(true);
    app.set_frappe_primary_action_text("Save".into());
    if payment_reconciliation::handles_amount(doc, table_key, field) {
        payment_reconciliation::edit_amount(app, state, desk, row);
        return true;
    }
    if super::master_fields::child_edited(app, state, desk, table_key, row, field) {
        return true;
    }
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return false; };
    if material_request::handles_row(doc, table_key, field) {
        edit_material_request_row(app, state, desk, row, field);
    } else if exchange_rate_revaluation::handles(doc, table_key, field) {
        edit_revaluation_account(app, state, desk, row, field);
    } else if stock_entry::handles(doc, table_key, field) {
        edit_stock_entry_row(app, state, desk, table_key, row, field);
    } else if journal_entry::handles(doc, table_key, field) {
        edit_journal_account(app, state, desk, row, field);
    } else if item_uom_cell(doc, table_key, field) {
        lookup_item_uom_factor(app, state, desk, row);
    } else if stock_warehouse_cell(doc, table_key, field) {
        edit_stock_warehouse(app, state, desk, row, field);
    } else if is_tax_account_edit(table_key, field) {
        edit_tax_account(app, state, desk, row);
    } else if table_key == "taxes" && field == "included_in_print_rate" {
        refresh_transaction_inclusive_tax(app, state, row, was_inclusive);
    } else if field == "item_code" && !value.is_empty() {
        process_grid_item(app, state, desk, table_key.to_owned(), row);
    } else if table_key == "items" && transaction_trigger_field(field) {
        refresh_transaction_item_edit(app, state, desk, row, field.to_owned());
    } else if tax_row_trigger_field(field) {
        refresh_tax_rows(app, state, table_key, Some(row));
    }
    if table_key == "taxes" && field == "charge_type" {
        apply_tax_charge_type(app, state, row);
    }
    true
}


pub(super) fn item_uom_cell(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == "Item" && table == "uoms" && field == "uom"
}

fn project_item_uom_field(app: &AppWindow, key: &str, value: &str) {
    let fields = app.get_child_modal_fields();
    if let Some((index, mut field)) = fields.iter().enumerate().find(|(_, field)| field.key == key) {
        field.value = value.into();
        fields.set_row_data(index, field);
    }
}

fn lookup_item_uom_factor(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, index: usize) {
    let Some(client) = state.erp_client.clone() else { return };
    let Some(doc) = state.frappe_current_document_payload.as_ref() else { return };
    let Some(row) = doc["uoms"].get(index) else { return };
    let Some(uom) = row["uom"].as_str().filter(|uom| !uom.is_empty()).map(str::to_owned) else { return };
    let stock_uom = doc["stock_uom"].clone();
    let args = serde_json::json!({"uom": uom, "stock_uom": stock_uom});
    let cell = GridLinkCell {
        table: "uoms".into(), index, name: row["name"].as_str().map(str::to_owned),
        revision: crate::frappe_write::child_table::child_rows_revision(),
    };
    if desk.form_draft.pending.get() {
        let mut pending = desk.pending_item_uoms.borrow_mut();
        if !pending.contains(&cell) {
            pending.push_back(cell);
        }
        return;
    }
    let original_factor = row["conversion_factor"].clone();
    app.set_item_uom_lookup_pending(true);
    spawn_form_operation(app, desk, move || {
        khitmee_erp::views::retry_when_busy(|| {
            client.post_method("erpnext.stock.doctype.item.item.get_uom_conv_factor", &args)
        })
    }, move |app, state, desk, result| {
        if let Some(doc) = state.frappe_current_document_payload.as_mut().filter(|doc| {
            doc["stock_uom"] == stock_uom && cell.row(doc)
                .is_some_and(|row| row["uom"] == uom && row["conversion_factor"] == original_factor)
        }) {
            match result {
                Ok(factor) if frappe_js_truthy(&factor) => {
                    let modal = &mut desk.write.state.child_row_modal;
                    if modal.open && modal.table_fieldname == "uoms" && modal.row_index == index {
                        if let Some(field) = modal.fields.iter().find(|field| field.key == "uom") {
                            project_item_uom_field(app, "uom", &field.value);
                        }
                        if let Some(field) = modal.fields.iter_mut().find(|field| field.key == "conversion_factor") {
                            field.value = crate::frappe_write::state::json_value_to_display_string(Some(&factor));
                            project_item_uom_field(app, "conversion_factor", &field.value);
                        }
                    }
                    doc["uoms"][index]["conversion_factor"] = factor;
                    repaint_frappe_form(app, state);
                }
                Ok(_) => {}
                Err(error) => show_alert(friendly_message(error.as_ref()), "red"),
            }
        }
        while !desk.form_draft.pending.get() {
            let Some(cell) = desk.pending_item_uoms.borrow_mut().pop_front() else { break; };
            if state.frappe_current_document_payload.as_ref().and_then(|doc| cell.row(doc)).is_some() {
                lookup_item_uom_factor(app, state, desk, cell.index);
            }
        }
        app.set_item_uom_lookup_pending(desk.form_draft.pending.get());
    });
}

pub(super) fn is_tax_account_edit(table: &str, field: &str) -> bool {
    table == "taxes" && field == "account_head"
}

fn show_tax_message(app: &AppWindow, message: &str) {
    app.set_frappe_message_title("Message".into());
    app.set_frappe_message_text(message.into());
    app.set_frappe_message_open(true);
}

pub(super) fn edit_tax_account(app: &AppWindow, state: &mut PilotState, desk: &FullDeskControllers, index: usize) {
    let Some(row) = state.frappe_current_document_payload.as_mut()
        .and_then(|doc| doc.get_mut("taxes")?.get_mut(index)) else { return };
    if !matches!(row["doctype"].as_str(), Some("Sales Taxes and Charges" | "Purchase Taxes and Charges"))
        || value_is_truthy(row.get("docstatus"))
    {
        return;
    }
    let Some(account) = row["account_head"].as_str().filter(|name| !name.is_empty()).map(str::to_owned) else { return };
    if !frappe_js_truthy(&row["charge_type"]) {
        row["account_head"] = "".into();
        repaint_frappe_form(app, state);
        show_tax_message(app, "Please select Charge Type first");
        return;
    }
    let Some(client) = state.erp_client.clone() else { return };
    let cell = GridLinkCell {
        table: "taxes".to_owned(), index, name: row["name"].as_str().map(str::to_owned),
        revision: crate::frappe_write::child_table::child_rows_revision(),
    };
    let requested_account = account.clone();
    spawn_form_operation(app, desk, move || {
        client.get_method("erpnext.controllers.accounts_controller.get_tax_rate", &[("account_head", &account)])
    }, move |app, state, desk, result| {
        let Some(current) = state.frappe_current_document_payload.as_ref().filter(|doc| {
            cell.row(doc).is_some_and(|row| row["account_head"] == requested_account)
        }) else { return };
        let account = match result {
            Ok(account) => account,
            Err(error) => {
                show_tax_message(app, &friendly_message(error.as_ref()));
                return;
            }
        };
        let mut doc = current.clone();
        let row = &mut doc["taxes"][index];
        let rate = account.get("tax_rate").filter(|rate| frappe_js_truthy(rate))
            .cloned().unwrap_or_else(|| 0.into());
        let rate_changed = row["charge_type"] != "Actual" && row["rate"].as_f64() != rate.as_f64();
        if row["charge_type"] != "Actual" {
            row["rate"] = rate;
        }
        row["description"] = account["account_name"].clone();
        if rate_changed {
            let settings = TransactionSettings {
                defaults: &state.sysdefaults, boot: state.frappe_boot.as_ref(),
                metadata: state.frappe_metadata.get(active_frappe_doctype(state)),
            };
            match super::super::transaction_totals::calculate_transaction_totals(&doc, &settings) {
                Ok(totals) => doc = totals,
                Err(error) => {
                    show_tax_message(app, &error);
                    return;
                }
            }
        }
        state.frappe_current_document_payload = Some(doc);
        repaint_frappe_form(app, state);
        refresh_grid_modal(app, state, desk, "taxes", index);
    });
}

pub(super) fn refresh_grid_modal(app: &AppWindow, state: &PilotState, desk: &mut FullDeskControllers, table: &str, index: usize) {
    let modal = &desk.write.state.child_row_modal;
    if modal.open && modal.table_fieldname == table && modal.row_index == index {
        let meta = grid_fields(state, table).map(|(_, child)| child);
        if let Some(doc) = &state.frappe_current_document_payload {
            desk.write.navigate_child_row_in_modal(doc, index, meta.as_ref());
            sync_write_dialogs_to_ui(app, desk);
        }
    }
}

pub(super) fn choose_grid_link(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers,
    cell: &GridLinkCell, field: &str, value: &str,
) {
    if state.frappe_current_document_payload.as_ref().and_then(|doc| cell.row(doc)).is_some()
        && edit_grid_field(app, state, desk, &cell.table, cell.index, field, value)
    {
        crate::frappe_core::form::render_frappe_form(app, state, true);
    }
}

/// Bulk entry and mapping replace the lone untouched local row.
pub(super) fn remove_untouched_starter_row(doc: &mut Value, key: &str, child: &Value) {
    let Some([row]) = doc[key].as_array().map(Vec::as_slice) else {
        return;
    };
    if !value_is_truthy(row.get("__islocal")) {
        return;
    }
    let mut checked = frappe_fields(child)
        .iter()
        .filter(|field| {
            value_is_truthy(field.get("reqd"))
                || (value_is_truthy(field.get("in_list_view"))
                    && !value_is_truthy(field.get("read_only")))
        })
        .filter_map(|field| Some((field["fieldname"].as_str()?, field)))
        .peekable();
    // A starter row can contain required defaults such as a conversion factor.
    if checked.peek().is_some()
        && checked.all(|(name, field)| {
            !crate::frappe_core::list::frappe_js_truthy(&row[name])
                || default_value_for_field(field).as_ref() == row.get(name)
        })
    {
        delete_child_row(doc, key, 0);
    }
}

pub(super) fn apply_tax_charge_type(app: &AppWindow, state: &mut PilotState, index: usize) {
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
    let row = &mut doc["taxes"][index];
    if !matches!(row["doctype"].as_str(), Some("Sales Taxes and Charges" | "Purchase Taxes and Charges")) {
        return;
    }
    let warning = validate_tax_charge_type(row);
    repaint_frappe_form(app, state);
    if let Some(message) = warning {
        app.set_frappe_message_title("Error".into());
        app.set_frappe_message_text(message.into());
        app.set_frappe_message_open(true);
    }
}

fn validate_tax_charge_type(row: &mut Value) -> Option<&'static str> {
    use super::super::list::{frappe_js_number, frappe_js_truthy};

    if let Some(account) = row["account_head"].as_str().filter(|value| !value.is_empty()) {
        if !frappe_js_truthy(&row["description"]) {
            row["description"] = account.rsplit_once(" - ").map_or("", |(name, _)| name).into();
        }
    }
    let has_reference = frappe_js_truthy(&row["row_id"]);
    match row["charge_type"].as_str().unwrap_or_default() {
        "" if has_reference || frappe_js_truthy(&row["rate"]) || frappe_js_truthy(&row["tax_amount"]) => {
            row["row_id"] = "".into();
            row["rate"] = serde_json::json!(0.0);
            row["tax_amount"] = serde_json::json!(0.0);
            Some("Please select Charge Type first")
        }
        "Actual" | "On Net Total" | "On Paid Amount" if has_reference => {
            row["row_id"] = "".into();
            Some("Can refer row only if the charge type is 'On Previous Row Amount' or 'Previous Row Total'")
        }
        "On Previous Row Amount" | "On Previous Row Total" if has_reference => {
            let index = frappe_js_number(&row["idx"]);
            if index == 1.0 {
                row["charge_type"] = "".into();
                Some("Cannot select charge type as 'On Previous Row Amount' or 'On Previous Row Total' for first row")
            } else if frappe_js_number(&row["row_id"]) >= index {
                row["row_id"] = "".into();
                Some("Cannot refer row number greater than or equal to current row number for this Charge type")
            } else {
                None
            }
        }
        _ => None,
    }
}

fn grid_transfer_fields(child: &Value) -> impl Iterator<Item = &Value> {
    frappe_fields(child).iter().filter(|field| {
        field["fieldname"].is_string()
            && !value_is_truthy(field.get("hidden"))
            && !value_is_truthy(field.get("is_virtual"))
            && !value_is_truthy(field.get("read_only"))
            && !matches!(field["fieldtype"].as_str(),
                Some("Tab Break" | "Section Break" | "Column Break" | "Read Only" | "Button"
                    | "Heading" | "HTML" | "Table" | "Table MultiSelect" | "Fold"))
    })
}

fn parse_grid_csv(text: &str, child: &Value) -> Result<Vec<Vec<(String, String)>>, String> {
    let mut reader = csv::Reader::from_reader(text.trim_start_matches('\u{feff}').as_bytes());
    let fields = grid_transfer_fields(child).collect::<Vec<_>>();
    let keys = reader.headers().map_err(|error| error.to_string())?.iter()
        .map(|header| fields.iter().find(|field| field["fieldname"] == header || field["label"] == header)
            .and_then(|field| field["fieldname"].as_str())
            .ok_or_else(|| format!("Unknown or read-only column: {header}")))
        .collect::<Result<Vec<_>, _>>()?;
    reader.records().map(|record| record.map_err(|error| error.to_string()).map(|record| {
        keys.iter().zip(record.iter()).map(|(key, value)| ((*key).to_owned(), value.to_owned())).collect()
    })).collect()
}

fn export_grid_csv(doc: &Value, key: &str, table: &Value, child: &Value) -> Result<ExportOutcome, String> {
    use crate::frappe_report::export::{default_export_dir, export_report_to_dir, ExportFormat};
    use khitmee_erp::report::{ReportColumn, ReportResult, ReportRow};

    let label = table["label"].as_str().unwrap_or(key);
    let columns: Vec<_> = grid_transfer_fields(child).filter_map(|field| Some(ReportColumn {
        fieldname: field["fieldname"].as_str()?.to_owned(),
        label: field["fieldname"].as_str()?.to_owned(),
        fieldtype: field["fieldtype"].as_str()?.to_owned(),
        options: String::new(),
        width: 0.0,
        hidden: false,
    })).collect();
    let rows = doc[key].as_array().into_iter().flatten().map(|row| ReportRow {
        source_index: 0,
        values: columns.iter().map(|column| row[&column.fieldname].clone()).collect(),
        indent: 0,
        is_total_row: false,
        bold: false,
    }).collect();
    let result = ReportResult {
        report_name: format!("{} {label}", doc["name"].as_str().unwrap_or_default()),
        columns,
        rows,
        report_summary: Vec::new(),
        chart: None,
        skip_total_row: true,
        add_total_row: false,
        execution_time: None,
        message: None,
    };
    export_report_to_dir(&result, &default_export_dir(), ExportFormat::Csv).map_err(|error| error.to_string())
}

pub(super) fn refresh_transaction_inclusive_tax(
    app: &AppWindow, state: &mut PilotState, index: usize, was_inclusive: bool,
) {
    let doctype = active_frappe_doctype(state);
    if !transaction_item_doctype(doctype) {
        return;
    }
    let settings = TransactionSettings {
        defaults: &state.sysdefaults,
        boot: state.frappe_boot.as_ref(),
        metadata: state.frappe_metadata.get(doctype),
    };
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
    let mut preview = doc.clone();
    let Some(rows) = preview["taxes"].as_array_mut().filter(|rows| index < rows.len()) else { return };
    let validation = (0..rows.len()).try_for_each(|i| {
            if let Some(message) = validate_tax_charge_type(&mut rows[i]) {
                return Err(message.to_owned());
            }
            transaction_triggers::validate_inclusive_tax(rows, i)
    });
    let result = validation.and_then(|()| calculate_transaction_totals(&preview, &settings));
    match &result {
        Ok(totals) => *doc = totals.clone(),
        Err(_) => doc["taxes"][index]["included_in_print_rate"] = u8::from(was_inclusive).into(),
    }
    repaint_frappe_form(app, state);
    if let Err(message) = result {
        show_tax_message(app, &message);
    }
}

fn transaction_item_doctype(doctype: &str) -> bool {
    matches!(
        doctype,
        "Quotation" | "Sales Order" | "Delivery Note" | "Sales Invoice"
            | "Supplier Quotation" | "Purchase Order" | "Purchase Receipt" | "Purchase Invoice"
    )
}

pub(super) fn edit_material_request_row(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    index: usize,
    field: &str,
) {
    let (Some(client), Some(mut doc)) = (
        state.erp_client.clone(),
        state.frappe_current_document_payload.clone(),
    ) else {
        return;
    };
    let boot = state.frappe_boot.clone().unwrap_or(Value::Null);
    let field = field.to_owned();
    let original = doc.clone();
    spawn_form_operation(app, desk, move || -> Result<_, String> {
        let warning = material_request::edit_row(&client, &boot, &mut doc, index, &field)?;
        Ok((doc, warning))
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok((doc, warning)) => {
                show_transaction_item_result(app, state, desk, doc, Some((index, Some(index))), None);
                if let Some(warning) = warning {
                    app.set_frappe_message_title("Message".into());
                    app.set_frappe_message_text(warning.into());
                    app.set_frappe_message_open(true);
                }
            }
            Err(error) => show_alert(error, "red"),
        }
    });
}

pub(super) fn tax_row_trigger_field(field: &str) -> bool {
    matches!(field, "rate" | "tax_amount" | "row_id")
}

pub(super) fn refresh_tax_rows(
    app: &AppWindow, state: &mut PilotState, table: &str, edited_row: Option<usize>,
) -> bool {
    let doctype = active_frappe_doctype(state);
    if table != "taxes" || !transaction_item_doctype(doctype) {
        return false;
    }
    let settings = TransactionSettings {
        defaults: &state.sysdefaults,
        boot: state.frappe_boot.as_ref(),
        metadata: state.frappe_metadata.get(doctype),
    };
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return false };
    let validation = doc["taxes"].as_array_mut().and_then(|rows| {
        edited_row.and_then(|index| rows.get_mut(index)).and_then(validate_tax_charge_type)
            .or_else(|| rows.iter_mut().find_map(validate_tax_charge_type))
    });
    let error = match validation {
        Some(message) => Some(message.to_owned()),
        None => match calculate_transaction_totals(doc, &settings) {
            Ok(totals) => { *doc = totals; None }
            Err(error) => Some(error),
        },
    };
    doc["__unsaved"] = serde_json::json!(1);
    state.frappe_form_dirty = true;
    repaint_frappe_form(app, state);
    if let Some(message) = error {
        show_tax_message(app, &message);
    }
    true
}

pub(super) fn refresh_tax_modal_totals(
    app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, index: Option<usize>,
) -> bool {
    if !refresh_tax_rows(app, state, &desk.write.state.child_row_modal.table_fieldname, index) {
        return false;
    }
    let modal = &desk.write.state.child_row_modal;
    if modal.open {
        let row = modal.row_index;
        let meta = grid_fields(state, "taxes").map(|(_, child)| child);
        if let Some(doc) = &state.frappe_current_document_payload {
            desk.write.navigate_child_row_in_modal(doc, row, meta.as_ref());
        }
    }
    true
}

pub(super) fn transaction_trigger_field(field: &str) -> bool {
    matches!(field,
        "qty" | "rejected_qty" | "stock_qty" | "uom" | "conversion_factor" | "price_list_rate" | "rate"
            | "discount_percentage" | "discount_amount" | "margin_type" | "margin_rate_or_amount"
            | "warehouse" | "batch_no" | "serial_no" | "item_tax_template")
}

pub(super) fn refresh_transaction_item_edit(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    index: usize,
    field: String,
) {
    if !transaction_item_doctype(active_frappe_doctype(state)) {
        return;
    }
    if field == "rejected_qty" {
        let Some(draft) = state.frappe_current_document_payload.as_ref() else { return };
        let settings = TransactionSettings {
            defaults: &state.sysdefaults,
            boot: state.frappe_boot.as_ref(),
            metadata: state.frappe_metadata.get(active_frappe_doctype(state)),
        };
        match crate::frappe_core::transaction_triggers::apply_item_trigger(None, draft, index, &field, &settings) {
            Ok(doc) => show_transaction_item_result(
                app, state, desk, doc, Some((index, Some(index))), Some("rejected_qty"),
            ),
            Err(error) => show_alert(error, "red"),
        }
        return;
    }
    let (Some(client), Some(original)) = (
        state.erp_client.clone(),
        state.frappe_current_document_payload.clone(),
    ) else {
        return;
    };
    let draft = original.clone();
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get(active_frappe_doctype(state)).cloned();
    spawn_form_operation(
        app,
        desk,
        move || {
            let settings = TransactionSettings {
                defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
            };
            let mut warning = None;
            let preview = transaction_triggers::apply_item_trigger_with_feedback(
                Some(&client), &draft, index, &field, &settings, &mut warning,
            );
            (preview, warning)
        },
        move |app, state, desk, (result, warning)| {
            if state.frappe_current_document_payload.as_ref() != Some(&original) {
                return;
            }
            match result {
                Ok((mut preview, row)) => {
                    for key in ["__islocal", "__onload"] {
                        if let Some(value) = original.get(key) {
                            preview[key] = value.clone();
                        }
                    }
                    show_transaction_item_result(app, state, desk, preview, Some((index, row)), None);
                }
                Err(error) => show_alert(error, "red"),
            }
            if let Some(warning) = warning {
                app.set_frappe_message_title("Message".into());
                app.set_frappe_message_text(warning.into());
                app.set_frappe_message_open(true);
            }
        },
    );
}

fn edit_stock_entry_row(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, table: &str, index: usize, field: &str,
) {
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone())
    else { return };
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    let item_changed = field == "item_code";
    let additional_cost = table == "additional_costs";
    let field = field.to_owned();
    let original = doc.clone();
    spawn_form_operation(app, desk, move || -> Result<_, String> {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        let precision = settings.precision(&doc);
        if additional_cost {
            stock_entry::edit_additional_cost(&client, &mut doc, index, &field, boot.as_ref(), &precision)?;
        } else {
            stock_entry::edit_row(&client, &mut doc, index, &field, &precision)?;
        }
        Ok(doc)
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        let select = item_changed && !stock_selector::disabled(state.frappe_boot.as_ref()) && result.as_ref().is_ok_and(|doc| {
            let row = &doc["items"][index];
            frappe_js_truthy(&row["has_serial_no"]) || frappe_js_truthy(&row["has_batch_no"])
        });
        match result {
            Ok(doc) => show_transaction_item_result(app, state, desk, doc, None, None),
            Err(error) => show_alert(error, "red"),
        }
        if select {
            stock_selector::open(app, state, desk, index, false);
        }
    });
}

fn edit_revaluation_account(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    index: usize,
    field: &str,
) {
    let (Some(client), Some(mut doc)) = (
        state.erp_client.clone(),
        state.frappe_current_document_payload.clone()
            .filter(|doc| doc["doctype"] == "Exchange Rate Revaluation"),
    ) else { return };
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Exchange Rate Revaluation").cloned();
    let field = field.to_owned();
    let original = doc.clone();
    spawn_form_operation(app, desk, move || -> Result<_, String> {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        exchange_rate_revaluation::edit_row(&client, &mut doc, index, &field, &settings)?;
        Ok(doc)
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok(doc) => show_transaction_item_result(app, state, desk, doc, None, None),
            Err(error) => exchange_rate_revaluation::show_message(app, &error),
        }
    });
}

pub(super) fn refresh_revaluation_totals(state: &mut PilotState, key: &str) {
    let Some(doc) = state.frappe_current_document_payload.as_mut()
        .filter(|doc| key == "accounts" && doc["doctype"] == "Exchange Rate Revaluation")
    else { return };
    let settings = TransactionSettings {
        defaults: &state.sysdefaults, boot: state.frappe_boot.as_ref(),
        metadata: state.frappe_metadata.get("Exchange Rate Revaluation"),
    };
    exchange_rate_revaluation::refresh_total(doc, &settings);
}

pub(super) fn refresh_journal_totals(state: &mut PilotState, key: &str) {
    let Some(doc) = state.frappe_current_document_payload.as_mut()
        .filter(|doc| key == "accounts" && doc["doctype"] == "Journal Entry")
    else { return };
    let settings = TransactionSettings {
        defaults: &state.sysdefaults, boot: state.frappe_boot.as_ref(),
        metadata: state.frappe_metadata.get("Journal Entry"),
    };
    let precision = settings.precision(doc);
    journal_entry::update_totals(doc, &precision);
}

pub(super) fn journal_balance(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, method: &'static str) {
    let (Some(client), Some(mut draft)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone()
        .filter(|doc| doc["doctype"] == "Journal Entry" && doc["docstatus"] == 0)) else { return };
    let original = draft.clone();
    let settings = TransactionSettings {
        defaults: &state.sysdefaults, boot: state.frappe_boot.as_ref(), metadata: state.frappe_metadata.get("Journal Entry"),
    };
    if method == "get_balance" {
        let precision = settings.precision(&draft);
        journal_entry::update_totals(&mut draft, &precision);
    }
    spawn_form_operation(app, desk, move || {
        if method != "get_outstanding_invoices" {
            return client.update_draft_from_document_method(&draft, method)
                .map_err(|error| friendly_message(error.as_ref()));
        }
        let result = client.call_document_method(&draft, method, &Value::Null)
            .map_err(|error| friendly_message(error.as_ref()))?;
        result["docs"].as_array().into_iter().flatten().find(|doc| {
            doc["doctype"] == draft["doctype"] && doc["name"] == draft["name"]
        }).cloned().ok_or_else(|| "Get Outstanding Invoices did not return the draft document".into())
    }, move |app, state, _, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) { return; }
        match result {
            Ok(doc) => {
                state.frappe_current_document_payload = Some(doc);
                state.frappe_form_dirty = true;
                repaint_frappe_form(app, state);
            }
            Err(error) => show_frappe_form_error(app, "Journal Entry", &error),
        }
    });
}

fn edit_journal_account(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, index: usize, field: &str,
) {
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone())
    else { return };
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Journal Entry").cloned();
    let field = field.to_owned();
    let original = doc.clone();
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        journal_entry::edit_account(&client, &mut doc, index, &field, &settings).map(|()| doc)
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok(doc) => show_transaction_item_result(app, state, desk, doc, None, None),
            Err(error) => show_frappe_form_error(app, "Update account", &error),
        }
    });
}

fn stock_warehouse_cell(doc: &Value, table: &str, field: &str) -> bool {
    doc["doctype"] == "Stock Entry" && table == "items" && matches!(field, "s_warehouse" | "t_warehouse")
}

fn edit_stock_warehouse(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, index: usize, field: &str,
) {
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone())
    else { return };
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    let original = doc.clone();
    if field == "s_warehouse" && frappe_js_truthy(&doc["items"][index][field]) {
        doc["items"][index]["allow_zero_valuation_rate"] = serde_json::json!(0);
    }
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        let precision = settings.precision(&doc);
        stock_warehouses::revalue_warehouse(&client, &mut doc, index, &precision).map(|()| doc)
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok(doc) => show_transaction_item_result(app, state, desk, doc, None, None),
            Err(error) => show_alert(error, "red"),
        }
    });
}

fn show_transaction_item_result(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    doc: Value,
    edited_row: Option<(usize, Option<usize>)>,
    edited_field: Option<&str>,
) {
    let modal = &desk.write.state.child_row_modal;
    let table = &modal.table_fieldname;
    let row = modal.row_index;
    let row_name = state.frappe_current_document_payload.as_ref()
        .and_then(|original| original[table][row]["name"].as_str())
        .filter(|name| !name.is_empty());
    let next_row = if table == "items" && edited_row.is_some_and(|(old, _)| old == row) {
        edited_row.and_then(|(_, new)| new)
    } else if let Some(row_name) = row_name {
        doc[table].as_array().and_then(|rows| {
            rows.iter().position(|row| row["name"].as_str() == Some(row_name))
        })
    } else {
        Some(row)
    };
    let name = state.frappe_current_document.clone();
    state.frappe_current_document_payload = Some(doc.clone());
    crate::frappe_core::form::refresh_frappe_form_with_document(app, state, &name, Some(doc));
    let modal = &desk.write.state.child_row_modal;
    if modal.open {
        let meta = grid_fields(state, &modal.table_fieldname).map(|(_, meta)| meta);
        let editing = edited_field.and_then(|key| modal.fields.iter().find(|field| field.key == key))
            .map(|field| field.value.clone());
        let reopened = next_row.zip(state.frappe_current_document_payload.as_ref())
            .is_some_and(|(index, doc)| desk.write.navigate_child_row_in_modal(doc, index, meta.as_ref()));
        if reopened {
            if let Some(value) = editing {
                if let Some(field) = desk.write.state.child_row_modal.fields.iter_mut()
                    .find(|field| Some(field.key.as_str()) == edited_field)
                {
                    field.value = value;
                }
            }
        } else {
            desk.write.state.child_row_modal.close();
        }
        sync_write_dialogs_to_ui(app, desk);
    }
}

pub(super) fn process_grid_item(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    table: String,
    index: usize,
) {
    let doctype = active_frappe_doctype(state);
    if !transaction_item_doctype(doctype) {
        return;
    }
    let legacy = value_is_truthy(state.frappe_boot.as_ref().and_then(|boot| {
        boot["sysdefaults"].get("use_legacy_js_reactivity")
    }));
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get(active_frappe_doctype(state)).cloned();
    let (Some(client), Some(doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone())
    else { return };
    let original = doc.clone();
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings {
            defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref(),
        };
        transaction_triggers::select_item(&client, doc, &table, index, legacy, &settings)
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) {
            return;
        }
        match result {
            Ok(Some(doc)) => {
                let select = stock_selector::transaction_autopens(
                    &doc, &doc["items"][index], state.frappe_boot.as_ref(),
                );
                show_transaction_item_result(app, state, desk, doc, Some((index, Some(index))), None);
                if select {
                    stock_selector::open(app, state, desk, index, false);
                }
            }
            Ok(None) => {}
            Err(error) => show_alert(error, "red"),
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

pub(super) fn reload_form(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some((client, doctype, name)) = saved_form_session(app, state, "Reload") else { return };
    spawn_form_operation(
        app,
        desk,
        move || khitmee_erp::views::retry_when_busy(|| {
            if doctype == payment_reconciliation::DOCTYPE {
                client.load_single_doc(&doctype).map(|bundle| bundle.doc)
            } else {
                client.get_document(&doctype, &name)
            }
        })
            .map_err(|err| friendly_message(err.as_ref())),
        move |app, state, _, result| match result {
            Ok(mut document) => {
                let name = state.frappe_current_document.clone();
                state.frappe_form_dirty = false;
                if document["doctype"] == payment_reconciliation::DOCTYPE {
                    payment_reconciliation::onload(&mut document, state.frappe_boot.as_ref());
                }
                crate::frappe_core::form::refresh_frappe_form_with_document(app, state, &name, Some(document));
            }
            Err(error) => show_alert(error, "red"),
        },
    );
}

pub(crate) fn amend_form(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some((client, doctype, name)) = saved_form_session(app, state, "Amend") else { return };
    let Some(document) = state.frappe_current_document_payload.clone() else { return };
    spawn_form_operation(
        app,
        desk,
        move || {
            let result = khitmee_erp::views::retry_when_busy(|| client.post_method(
                "frappe.client.is_document_amended",
                &serde_json::json!({"doctype": doctype, "docname": name}),
            )).map_err(|err| friendly_message(err.as_ref()))?;
            if value_is_truthy(Some(&result))
                || result.as_str().is_some_and(|name| !name.is_empty())
            {
                return Err("This document is already amended, you cannot ammend it again".to_owned());
            }
            Ok((doctype, khitmee_erp::write_path::build_amended_doc(&document)))
        },
        move |app, state, desk, result| match result {
            Ok((doctype, draft)) => open_new_form(app, state, desk, doctype, Some(draft)),
            Err(error) => show_alert(error, "red"),
        },
    );
}

pub(super) fn start_link_search(
    app: &AppWindow,
    desk: &mut FullDeskControllers,
    client: ErpClient,
    key: &str,
    label: &str,
    target: &str,
    query: &str,
    state: &PilotState,
    grid_cell: Option<GridLinkCell>,
) {
    if target.is_empty() {
        return;
    }
    let doctype = active_frappe_doctype(state);
    let quick = &desk.write.state.quick_entry;
    let attribute = super::item_variants::is_attribute_search(desk, key, target).then(|| key.to_owned());
    let update_items = desk.update_items.as_ref();
    let options = desk.source_picker.as_ref()
        .and_then(|picker| picker.link_options(key, state.frappe_current_document_payload.as_ref()?))
        .or_else(|| desk.procurement_dialog.as_ref()?.lookup(key))
        .or_else(|| {
            let doc = state.frappe_current_document_payload.as_ref()?;
            (app.get_request_transit_open() && key == "in_transit_warehouse").then(|| serde_json::json!({
                "filters": {"company": doc["company"], "is_group": 0, "warehouse_type": "Transit"},
            }))
        })
        .or_else(|| update_items.and_then(|dialog| dialog.search_options(key)))
        .or_else(|| stock_selector::link_options(state, quick, key))
        .or_else(|| super::journal_actions::link_options(state, quick, key))
        .or_else(|| payment_reconciliation::difference_query(state.frappe_current_document_payload.as_ref()?, quick, key));
    let account_filters = payment_outstanding::account_prompt_filters(app, state.frappe_current_document_payload.as_ref(), key);
    let party_filters = super::party_items::search_filters(state, desk, key, target);
    let reference = if update_items.is_some() { doctype.to_owned() } else { quick.doctype.clone() };
    let request = if let Some(request) = super::stock_entry_actions::link_request(state, quick, key, query) {
        Some((request, None))
    } else if app.get_item_stock_dialog_open() && key == super::item_stock::TARGET && target == "Warehouse" {
        let page_length = state.frappe_boot.as_ref().and_then(|boot| boot["sysdefaults"]["link_field_results_limit"].as_i64())
            .filter(|limit| *limit > 0).unwrap_or(10);
        Some((serde_json::json!({"doctype": target, "txt": query, "page_length": page_length,
            "reference_doctype": "", "link_fieldname": key, "filters": {"is_group": 0}}), None))
    } else if quick.open || update_items.is_some() || options.is_some() {
        None
    } else {
        let child = &desk.write.state.child_row_modal;
        let doc = state.frappe_current_document_payload.as_ref().unwrap_or(&Value::Null);
        let grid = grid_cell.as_ref().and_then(|cell| grid_fields(state, &cell.table));
        let (table, row, reference) = if let Some(cell) = &grid_cell {
            let Some((table, _)) = &grid else { return };
            let Some(row) = cell.row(doc) else { return };
            (cell.table.as_str(), row, table["options"].as_str().unwrap_or_default())
        } else if child.open {
            (child.table_fieldname.as_str(), &doc[&child.table_fieldname][child.row_index],
                child.child_doctype.as_str())
        } else {
            ("", &Value::Null, doctype)
        };
        let metadata = state.frappe_metadata.get(doctype);
        let parent_meta = metadata.and_then(|meta| extract_doctype_meta(meta, doctype));
        let field_meta = metadata.and_then(|meta| extract_doctype_meta(meta, reference));
        let ignore_user_permissions = field_meta.as_ref().and_then(|meta| frappe_fields(meta)
            .iter().find(|field| field["fieldname"] == key))
            .and_then(|field| field.get("ignore_user_permissions"));
        let form = FormLink {
            doc, row, doctype, table, reference, field: key, target,
            boot: state.frappe_boot.as_ref().unwrap_or(&Value::Null),
            parent_fields: parent_meta.as_ref().map(frappe_fields).unwrap_or_default(),
            fields: field_meta.as_ref().map(frappe_fields).unwrap_or_default(),
            ignore_user_permissions,
        };
        match form.request_with_feedback(query) {
            Ok((mut request, warning)) => {
                if state.desk_loads.form_extras.as_ref().and_then(|extras| extras.dimensions.as_ref())
                    .is_some_and(|dimensions| dimensions.contains(key, target))
                {
                    form.set_dimension_query(&mut request);
                }
                if doctype == payment_reconciliation::DOCTYPE && table.is_empty() {
                    if let Some((company, dimensions)) = state.desk_loads.reconciliation_dimensions.as_ref() {
                        if doc["company"] == *company {
                            if let Some(dimension) = dimensions.as_array().into_iter().flatten().find(|dimension| dimension["fieldname"] == key) {
                                request["filters"] = dimension["filters"].clone();
                            }
                        }
                    }
                }
                if let Some(warning) = warning {
                    show_alert(warning.message, "orange");
                    reveal_link_prerequisite(app, desk, warning.field);
                }
                let cached = state.desk_loads.form_extras.as_ref()
                    .and_then(|extras| extras.item_price_filters.as_ref())
                    .filter(|(item, _)| doctype == "Item Price" && key == "price_list"
                        && doc["item_code"] == item.as_str());
                let lookup = if let Some((_, filters)) = cached {
                    request["filters"] = filters.clone();
                    None
                } else {
                    form.lookup()
                };
                Some((request, lookup))
            }
            Err(message) => {
                desk.write.dismiss_link_popup();
                sync_write_dialogs_to_ui(app, desk);
                show_alert(message, "red");
                return;
            }
        }
    };
    let view = FormView::capture(desk, app.get_current_screen());
    let popup = &mut desk.write.state.link_popup;
    popup.open_for(key, label, target, query);
    popup.grid_cell = grid_cell;
    let generation = popup.generation;
    let target = target.to_owned();
    let query = query.to_owned();
    let debounced = request.is_some() && !query.is_empty();
    app.set_link_popup_allow_create(false);
    sync_write_dialogs_to_ui(app, desk);
    let weak = app.as_weak();
    let (session, timer_view) = (view.session, view.clone());
    let search = move || spawn_erp(
        weak,
        move || khitmee_erp::views::retry_when_busy(|| {
            if let Some(attribute) = &attribute {
                client.post_method("erpnext.stock.doctype.item.item.get_item_attribute",
                    &serde_json::json!({"parent":attribute, "attribute_value":query})).map(|values| {
                    values.as_array().into_iter().flatten().filter_map(|row| {
                        Some(khitmee_erp::write_path::LinkSearchOption {
                            value: row["attribute_value"].as_str()?.to_owned(), description: String::new(),
                        })
                    }).collect()
                })
            } else if let Some(filters) = &party_filters {
                client.post_method("frappe.desk.search.search_link", &serde_json::json!({
                    "doctype":target, "txt":query, "page_length":20,
                    "query":super::party_items::ITEM_QUERY, "filters":filters,
                })).map(|response| khitmee_erp::write_path::parse_link_search_results(&response))
            } else if let Some(options) = &options {
                client.post_method("frappe.desk.search.search_link", &serde_json::json!({
                    "doctype": target, "txt": query, "page_length": 20, "filters": options["filters"],
                    "query": options["query"],
                })).map(|response| khitmee_erp::write_path::parse_link_search_results(&response))
            } else if let Some((request, lookup)) = &request {
                match lookup {
                    Some(lookup) => {
                        let mut request = request.clone();
                        lookup.apply(&client, &mut request)?;
                        client.search_form_link(&request)
                    }
                    None => client.search_form_link(request),
                }
            } else {
                client.search_link(&target, &query, Some(&reference), account_filters.as_ref(), 20)
            }
        }).map_err(|err| friendly_message(err.as_ref())),
        move |app, result| {
            let Some((state, desk)) = active_session(view.session) else { return };
            let mut desk = desk.borrow_mut();
            if !view.is_current(&desk, app.get_current_screen())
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
            let quality_link = super::stock_production::quality_link_seed(&state.borrow(), &desk).is_some();
            app.set_link_popup_allow_create(!app.get_item_stock_dialog_open()
                && desk.source_picker.is_none()
                && desk.procurement_dialog.is_none()
                && !app.get_request_transit_open()
                && desk.update_items.is_none()
                && !desk.write.state.quick_entry.open
                && (quality_link || (!desk.write.state.child_row_modal.open
                    && desk.write.state.link_popup.grid_cell.is_none()))
                && frappe_boot_user_can(state.borrow().frappe_boot.as_ref(), "can_create",
                    &desk.write.state.link_popup.target_doctype));
            sync_write_dialogs_to_ui(&app, &desk);
        },
    );
    if debounced {
        let weak = app.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(500), move || {
            let Some(app) = weak.upgrade() else { return };
            let Some((_, desk)) = active_session(session) else { return };
            let desk = desk.borrow();
            let popup = &desk.write.state.link_popup;
            if popup.open && popup.generation == generation
                && timer_view.is_current(&desk, app.get_current_screen())
            {
                search();
            }
        });
    } else {
        search();
    }
}

pub(super) fn choose_child_link(
    app: &AppWindow,
    state: &mut PilotState,
    desk: &mut FullDeskControllers,
    field: &str,
    value: &str,
) {
    let modal = &desk.write.state.child_row_modal;
    let tax_account = is_tax_account_edit(&modal.table_fieldname, field);
    let stock_item = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| stock_entry::handles(doc, &modal.table_fieldname, field));
    let journal_account = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| journal_entry::handles(doc, &modal.table_fieldname, field));
    let revaluation_account = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| exchange_rate_revaluation::handles(doc, &modal.table_fieldname, field));
    let stock_warehouse = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| stock_warehouse_cell(doc, &modal.table_fieldname, field));
    let item_uom = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| item_uom_cell(doc, &modal.table_fieldname, field));
    let material_item = state.frappe_current_document_payload.as_ref()
        .is_some_and(|doc| material_request::handles_row(doc, &modal.table_fieldname, field));
    if app.get_frappe_form_busy()
        && (tax_account || stock_item || journal_account || revaluation_account || stock_warehouse || material_item
            || item_uom && !app.get_item_uom_lookup_pending())
    {
        return;
    }
    if tax_account {
        desk.uncommitted_tax_account = None;
    }
    let Some(doc) = state.frappe_current_document_payload.as_mut() else { return };
    if !desk.write.edit_child_row_field(doc, field, value) {
        return;
    }
    state.frappe_form_dirty = true;
    app.set_frappe_form_dirty(true);
    app.set_frappe_primary_action_text("Save".into());
    let modal_table = desk.write.state.child_row_modal.table_fieldname.clone();
    let modal_index = desk.write.state.child_row_modal.row_index;
    if payment_reconciliation::handles_amount(doc, &modal_table, field) {
        payment_reconciliation::edit_amount(app, state, desk, modal_index);
        return;
    }
    if super::master_fields::child_edited(app, state, desk, &modal_table, modal_index, field) {
        return;
    }
    if material_item {
        edit_material_request_row(app, state, desk, modal_index, field);
    } else if stock_item {
        edit_stock_entry_row(app, state, desk, &modal_table, modal_index, field);
    } else if journal_account {
        edit_journal_account(app, state, desk, modal_index, field);
    } else if revaluation_account {
        edit_revaluation_account(app, state, desk, modal_index, field);
    } else if item_uom {
        project_item_uom_field(app, "uom", value);
        lookup_item_uom_factor(app, state, desk, modal_index);
    } else if stock_warehouse {
        edit_stock_warehouse(app, state, desk, modal_index, field);
    } else if tax_account {
        edit_tax_account(app, state, desk, modal_index);
        refresh_grid_modal(app, state, desk, "taxes", modal_index);
    } else if field == "item_code" && !value.is_empty() {
        process_grid_item(app, state, desk, modal_table, modal_index);
    } else if modal_table == "items" && transaction_trigger_field(field) {
        refresh_transaction_item_edit(app, state, desk, modal_index, field.to_owned());
    }
}

fn reveal_link_prerequisite(app: &AppWindow, desk: &FullDeskControllers, field: &'static str) {
    let view = FormView::capture(desk, app.get_current_screen());
    let weak = app.as_weak();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        let Some(app) = weak.upgrade() else { return };
        let Some((state, desk)) = active_session(view.session) else { return };
        if !view.is_current(&desk.borrow(), app.get_current_screen()) {
            return;
        }
        let mut state = state.borrow_mut();
        super::super::form::reveal_form_field(&app, &mut state, field);
    });
}

pub(super) fn choose_form_link(
    app: &AppWindow,
    state: &PilotState,
    desk: &FullDeskControllers,
    key: String,
    target: String,
    chosen: String,
) {
    let Some(client) = state.erp_client.clone() else { return };
    let reference = active_frappe_doctype(state).to_owned();
    let transaction_header = transaction_item_doctype(&reference)
        && transaction_triggers::header_triggers(&reference, &key);
    let company_defaults = key == "company" && state.frappe_current_document.is_empty();
    let sysdefaults = state.sysdefaults.clone();
    let metadata = state.frappe_metadata.get(&reference).cloned();
    let meta = metadata.as_ref().and_then(|payload| extract_doctype_meta(payload, &reference));
    let field_meta = meta.as_ref().map(frappe_fields).unwrap_or_default();
    let validation = state.frappe_current_document_payload.as_ref()
        .filter(|doc| party_primary_link(doc, &key).is_some() || doc["doctype"] == "Stock Entry"
            && matches!(key.as_str(), "source_warehouse_address" | "target_warehouse_address"))
        .and_then(|doc| {
            FormLink {
                doc, row: &Value::Null, doctype: &reference, table: "", reference: &reference,
                field: &key, target: &target, boot: state.frappe_boot.as_ref().unwrap_or(&Value::Null),
                parent_fields: field_meta, fields: field_meta,
                ignore_user_permissions: field_meta.iter().find(|field| field["fieldname"] == key)
                    .and_then(|field| field.get("ignore_user_permissions")),
            }.request_with_feedback(&chosen).ok().map(|(request, _)| request)
        });
    let draft = state.frappe_current_document_payload.as_ref().filter(|doc| {
        transaction_header
            || super::party_groups::supplier_group_edited(doc, &key)
            || party_primary_link(doc, &key).is_some()
            || stock_warehouses::handles(doc, &key)
            || super::stock_manufacturing::handles(doc, &key)
            || journal_entry::handles_header(doc, &key)
            || material_request::handles_header(doc, &key)
            || transaction_defaults::contact_trigger(doc, &key)
            || (state.frappe_current_document.is_empty() && transaction_defaults::triggers(doc, &key))
    }).map(|doc| (doc.clone(), state.frappe_boot.clone().unwrap_or_default()));
    let mut fields: Vec<_> = field_meta.iter().filter_map(|field| {
        let (link, source) = field["fetch_from"].as_str()?.split_once('.')?;
        let destination = field["fieldname"].as_str()?;
        (link == key).then(|| (source.to_owned(), destination.to_owned(),
            value_is_truthy(field.get("fetch_if_empty"))))
    }).collect();
    let fetch = match (reference.as_str(), key.as_str()) {
        ("Customer", "lead_name") => Some(("company_name", "customer_name")),
        ("Customer", "default_sales_partner") => Some(("commission_rate", "default_commission_rate")),
        _ => None,
    };
    if let Some((source, destination)) = fetch.filter(|(_, destination)| !fields.iter().any(|(_, name, _)| name.as_str() == *destination)) {
        fields.push((source.into(), destination.into(), false));
    }
    if reference == "Item Price" {
        let fetches: &[(&str, &str)] = match key.as_str() {
            "item_code" => &[("item_name", "item_name"), ("description", "item_description"), ("stock_uom", "uom")],
            "price_list" => &[("buying", "buying"), ("selling", "selling"), ("currency", "currency")],
            _ => &[],
        };
        for &(source, destination) in fetches {
            if !fields.iter().any(|(_, name, _)| name == destination) {
                fields.push((source.into(), destination.into(), false));
            }
        }
    }
    spawn_form_operation(app, desk, move || {
        let sources: Vec<_> = fields.iter().map(|(source, _, _)| source.as_str()).collect();
        let values = khitmee_erp::views::retry_when_busy(|| match &validation {
            Some(request) => client.validate_form_link(request, &sources),
            None => client.validate_link_and_fetch(&target, &chosen, &reference, &sources),
        }).map_err(|error| friendly_message(error.as_ref()))?;
        let name = values["name"].as_str().ok_or_else(|| format!("Could not find {target}: {chosen}"))?;
        let mut fetched: Vec<_> = fields.into_iter().filter_map(|(source, destination, only_empty)| {
            values.get(source).cloned().map(|value| (destination, value, only_empty))
        }).collect();
        let mut warning = None;
        let defaults = if let Some((mut draft, boot)) = draft {
            let stock_warehouse = stock_warehouses::handles(&draft, &key);
            if set_edited_field(&mut draft, &key, "Link", name) || stock_warehouse && key != "outgoing_stock_entry" {
                let previous_purpose = draft["purpose"].clone();
                // Customer and supplier links can fetch the fields used to default an in-transit warehouse.
                for (field, value, only_empty) in fetched.drain(..) {
                    if !only_empty || !value_is_truthy(draft.get(&field)) {
                        draft[field] = value;
                    }
                }
                let settings = TransactionSettings {
                    defaults: &sysdefaults, boot: boot.is_object().then_some(&boot),
                    metadata: metadata.as_ref(),
                };
                if stock_warehouse {
                    let precision = settings.precision(&draft);
                    stock_warehouses::apply_header(&client, &mut draft, &key, &previous_purpose, &precision)?;
                } else {
                    warning = apply_edited_header(&client, &boot, &mut draft, &key, &settings, transaction_header, company_defaults)?;
                }
                Some(draft)
            } else {
                None
            }
        } else {
            None
        };
        Ok((key, name.to_owned(), fetched, defaults, warning))
    }, move |app, state, desk, result: Result<_, String>| {
        match result {
            Ok((key, name, fetched, defaults, warning)) => {
                if payment_reconciliation::edit_header(app, state, desk, &key, "Link", &name) {
                    return;
                }
                edit_frappe_form_field(app, state, &key, "Link", &name);
                if let Some(defaults) = defaults {
                    state.frappe_current_document_payload = Some(defaults);
                }
                if let Some(doc) = state.frappe_current_document_payload.as_mut() {
                    for (field, value, only_empty) in fetched {
                        if (!only_empty || !value_is_truthy(doc.get(&field))) && doc[&field] != value {
                            doc[field] = value;
                            state.frappe_form_dirty = true;
                        }
                    }
                }
                let name = state.frappe_current_document.clone();
                if key == "shipping_rule" || warning.is_some() || state.frappe_current_document_payload.as_ref()
                    .is_some_and(|doc| doc["doctype"] == "Stock Entry"
                        && matches!(key.as_str(), "source_warehouse_address" | "target_warehouse_address" | "cost_center"))
                {
                    repaint_frappe_form(app, state);
                    if let Some(message) = warning {
                        show_transaction_header_warning(app, &key, &message);
                    }
                } else {
                    refresh_frappe_form(app, state, &name);
                }
            }
            Err(error) => {
                show_frappe_form_error(app, "Update field", &error);
                show_alert(error, "red");
            }
        }
    });
}

fn apply_edited_header(
    client: &ErpClient, boot: &Value, doc: &mut Value, key: &str,
    settings: &TransactionSettings<'_>, transaction_header: bool, company_defaults: bool,
) -> Result<Option<String>, String> {
    if super::master_fields::restrict_to_companies(doc, key) {
        super::master_fields::apply_company_restriction(doc);
        return Ok(None);
    }
    if super::party_groups::supplier_group_edited(doc, key) {
        super::party_groups::set_supplier_defaults(client, doc)?;
        return Ok(None);
    }
    match party_primary_link(doc, key) {
        Some(PartyPrimaryLink::Address) => {
            let html = match doc[key].as_str().filter(|value| !value.is_empty()) {
                Some(address) => client.post_method(
                    "frappe.contacts.doctype.address.address.get_address_display",
                    &serde_json::json!({"address_dict": address}),
                ).map_err(|error| friendly_message(error.as_ref()))?
                    .as_str().unwrap_or_default().to_owned(),
                None => String::new(),
            };
            doc["primary_address"] = crate::frappe_report::format::strip_html_tags(&html).into();
            return Ok(None);
        }
        Some(PartyPrimaryLink::Contact) => {
            if doc[key].as_str().is_none_or(str::is_empty) {
                doc["mobile_no"] = "".into();
                doc["email_id"] = "".into();
                if let Some(meta) = settings.metadata.and_then(|payload|
                    extract_doctype_meta(payload, doc["doctype"].as_str().unwrap_or_default()))
                {
                    for field in frappe_fields(&meta) {
                        if let Some((link, _)) = field["fetch_from"].as_str().and_then(|value| value.split_once('.')) {
                            if let Some(destination) = field["fieldname"].as_str().filter(|_| link == key) {
                                doc[destination] = "".into();
                            }
                        }
                    }
                }
            }
            return Ok(None);
        }
        None => {}
    }
    if journal_entry::handles_header(doc, key) {
        journal_entry::edit_header(client, doc, key, settings)?;
        return Ok(None);
    }
    if material_request::handles_header(doc, key) {
        material_request::apply_header(doc, key);
        if key == "set_from_warehouse" {
            material_request::refresh_from_warehouse_rows(client, boot, doc)?;
        }
        if key == "company" {
            material_request::apply_company(client, doc, settings)?;
        }
        return Ok(None);
    }
    if super::stock_manufacturing::handles(doc, key) {
        super::stock_manufacturing::edit_header(client, doc, key, &settings.precision(doc))?;
        return Ok(None);
    }
    if transaction_header && key == "shipping_rule" {
        return Ok(transaction_triggers::apply_shipping_rule(client, doc, settings));
    }
    if transaction_header && key == "tax_category" {
        if let Some(message) = transaction_triggers::tax_category_prerequisite(doc, settings) {
            doc["tax_category"] = "".into();
            return Ok(Some(message));
        }
    }
    if transaction_header && !company_defaults {
        transaction_triggers::apply_header_trigger(client, doc, key, settings)?;
    } else {
        transaction_defaults::apply_trigger(client, boot, doc, key,
            (transaction_header && company_defaults).then_some(settings))?;
    }
    Ok(None)
}

enum PartyPrimaryLink {
    Address,
    Contact,
}

fn party_primary_link(doc: &Value, field: &str) -> Option<PartyPrimaryLink> {
    match (doc["doctype"].as_str()?, field) {
        ("Customer", "customer_primary_address") | ("Supplier", "supplier_primary_address") => Some(PartyPrimaryLink::Address),
        ("Customer", "customer_primary_contact") | ("Supplier", "supplier_primary_contact") => Some(PartyPrimaryLink::Contact),
        _ => None,
    }
}

fn show_transaction_header_warning(app: &AppWindow, key: &str, message: &str) {
    if key == "tax_category" {
        app.set_frappe_message_title("Cannot apply taxes".into());
        app.set_frappe_message_text(message.into());
        app.set_frappe_message_open(true);
    } else {
        show_frappe_form_error(app, "Update shipping rule", message);
    }
}

fn scan_stock_entry(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, input: &str) {
    if input.is_empty() { return; }
    let Some(client) = state.erp_client.clone() else { return };
    let Some(mut doc) = state.frappe_current_document_payload.clone().filter(|doc| doc["docstatus"] == 0) else { return };
    let original = doc.clone();
    let child = grid_fields(state, "items").map(|(_, child)| child);
    let defaults = state.sysdefaults.clone();
    let boot = state.frappe_boot.clone();
    let metadata = state.frappe_metadata.get("Stock Entry").cloned();
    let selector_enabled = !stock_selector::disabled(boot.as_ref());
    let input = input.to_owned();
    spawn_form_operation(app, desk, move || {
        let settings = TransactionSettings { defaults: &defaults, boot: boot.as_ref(), metadata: metadata.as_ref() };
        let precision = settings.precision(&doc);
        stock_entry::scan(&client, &mut doc, &input, child.as_ref(), &precision).map(|outcome| (doc, outcome))
    }, move |app, state, desk, result| {
        if state.frappe_current_document_payload.as_ref() != Some(&original) { return; }
        match result {
            Ok((doc, outcome)) => {
                state.frappe_current_document_payload = Some(doc);
                state.frappe_form_dirty = true;
                repaint_frappe_form(app, state);
                show_alert(outcome.message, "green");
                if let Some(index) = outcome.selector_row.filter(|_| selector_enabled) {
                    stock_selector::open(app, state, desk, index, false);
                }
            }
            Err(error) => show_alert(error, "red"),
        }
    });
}

pub(crate) fn edit_transaction_header(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers,
    key: &str, fieldtype: &str, text: &str,
) -> bool {
    if key == "is_fixed_asset" && active_frappe_doctype(state) == "Item" {
        return edit_item_fixed_asset(app, state, desk, fieldtype, text);
    }
    if super::item_opening::valuation_edited(app, state, desk, key, text) {
        return true;
    }
    if super::journal_voucher::edit(app, state, desk, key, fieldtype, text) {
        return true;
    }
    if key == "scan_barcode" && active_frappe_doctype(state) == "Stock Entry" {
        scan_stock_entry(app, state, desk, text);
        return true;
    }
    if super::payment_outstanding::edit_amount(app, state, desk, key, fieldtype, text, false) {
        return true;
    }
    let doctype = active_frappe_doctype(state);
    let transaction_header = transaction_item_doctype(doctype)
        && transaction_triggers::header_triggers(doctype, key);
    let company_defaults = key == "company" && state.frappe_current_document.is_empty();
    let Some(mut doc) = state.frappe_current_document_payload.as_ref().filter(|doc| {
        transaction_header
            || super::master_fields::restrict_to_companies(doc, key)
            || super::party_groups::supplier_group_edited(doc, key)
            || party_primary_link(doc, key).is_some()
            || stock_warehouses::handles(doc, key)
            || super::stock_manufacturing::handles(doc, key)
            || journal_entry::handles_header(doc, key)
            || material_request::handles_header(doc, key)
            || transaction_defaults::contact_trigger(doc, key)
            || (state.frappe_current_document.is_empty() && transaction_defaults::triggers(doc, key))
    }).cloned() else {
        return false;
    };
    if app.get_frappe_form_busy() || !set_edited_field(&mut doc, key, fieldtype, text) {
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return false };
    let boot = state.frappe_boot.clone().unwrap_or_default();
    let sysdefaults = state.sysdefaults.clone();
    let metadata = state.frappe_metadata.get(active_frappe_doctype(state)).cloned();
    let key = key.to_owned();
    let shipping_rule = key == "shipping_rule";
    let stock_header = doc["doctype"] == "Stock Entry"
        && matches!(key.as_str(), "source_warehouse_address" | "target_warehouse_address" | "cost_center" | "apply_putaway_rule");
    spawn_form_operation(app, desk, move || -> Result<_, String> {
        let settings = TransactionSettings {
            defaults: &sysdefaults, boot: boot.is_object().then_some(&boot),
            metadata: metadata.as_ref(),
        };
        let mut feedback = Value::Null;
        let warning = if key == "apply_putaway_rule" && stock_warehouses::handles(&doc, &key) {
            let precision = settings.precision(&doc);
            feedback = stock_warehouses::apply_putaway_rule(&client, &mut doc, &precision)?;
            None
        } else if stock_warehouses::handles(&doc, &key) {
            let previous_purpose = doc["purpose"].clone();
            let precision = settings.precision(&doc);
            stock_warehouses::apply_header(&client, &mut doc, &key, &previous_purpose, &precision)?;
            None
        } else {
            apply_edited_header(&client, &boot, &mut doc, &key, &settings, transaction_header, company_defaults)?
        };
        Ok((doc, warning, feedback))
    }, move |app, state, _, result| {
        match result {
            Ok((doc, warning, feedback)) => {
                state.frappe_current_document_payload = Some(doc);
                state.frappe_form_dirty = true;
                if shipping_rule || warning.is_some() || stock_header {
                    repaint_frappe_form(app, state);
                    if let Some(message) = warning {
                        show_transaction_header_warning(app, if shipping_rule { "shipping_rule" } else { "tax_category" }, &message);
                    }
                    stock_warehouses::show_putaway_feedback(app, &feedback);
                } else {
                    let name = state.frappe_current_document.clone();
                    refresh_frappe_form(app, state, &name);
                }
            }
            Err(error) => {
                repaint_frappe_form(app, state);
                show_frappe_form_error(app, "Update field", &error);
            }
        }
    });
    true
}

pub(in crate::frappe_core) fn item_asset_series(client: &ErpClient) -> Result<Option<String>, String> {
    client.post_method("erpnext.stock.doctype.item.item.get_asset_naming_series", &serde_json::json!({}))
        .map(|value| value.as_str().filter(|series| !series.is_empty()).map(str::to_owned))
        .map_err(|error| friendly_message(error.as_ref()))
}

fn edit_item_fixed_asset(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, fieldtype: &str, text: &str,
) -> bool {
    let Some(mut doc) = state.frappe_current_document_payload.clone() else { return false };
    if app.get_frappe_form_busy() || !set_edited_field(&mut doc, "is_fixed_asset", fieldtype, text) {
        return true;
    }
    let Some(client) = state.erp_client.clone() else { return false };
    doc["has_serial_no"] = serde_json::json!(0);
    doc["has_batch_no"] = serde_json::json!(0);
    doc["__unsaved"] = serde_json::json!(1);
    spawn_form_operation(app, desk, move || (doc, item_asset_series(&client)),
        |app, state, _, (mut doc, result)| {
            if let Ok(series) = &result {
                let fixed = value_is_truthy(doc.get("is_fixed_asset"));
                if fixed && value_is_truthy(doc.get("is_stock_item")) {
                    super::super::form::clear_item_tracking(&mut doc);
                }
                doc["is_stock_item"] = serde_json::json!(i32::from(!fixed));
                if let Some(series) = series {
                    state.desk_loads.form_extras.get_or_insert_with(Default::default)
                        .item_asset_naming_series = Some(series.clone());
                }
            }
            state.frappe_current_document_payload = Some(doc);
            state.frappe_form_dirty = true;
            repaint_frappe_form(app, state);
            if let Err(error) = result {
                show_frappe_form_error(app, "Load asset naming series", &error);
            }
        });
    true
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
    let view = FormView::capture(desk, app.get_current_screen());
    desk.write.state.quick_entry.busy = true;
    sync_write_dialogs_to_ui(app, desk);
    spawn_erp(
        app.as_weak(),
        move || {
            let result = writer.save_quick_entry(&client);
            (result, writer)
        },
        move |app, (result, writer)| {
            let Some((state, desk)) = active_session(view.session) else {
                return;
            };
            let mut desk = desk.borrow_mut();
            let mut state = state.borrow_mut();
            if let Ok(saved) = &result {
                let name = saved["name"].as_str().unwrap_or_default();
                super::super::route_cache::invalidate_after_write(&app, &mut state, &doctype, name);
            }
            if !view.is_current(&desk, app.get_current_screen())
                || !desk.write.state.quick_entry.busy
                || desk.write.state.quick_entry.doctype != doctype
            {
                return;
            }
            desk.write.state.quick_entry = writer.state.quick_entry;
            match result {
                Ok(saved) => {
                    show_alert("Saved", "green");
                    if let Some(name) = saved["name"].as_str().filter(|name| !name.is_empty()) {
                        if let Some(key) = link_source {
                            if !edit_transaction_header(&app, &state, &desk, &key, "Link", name) {
                                edit_frappe_form_field(&app, &mut state, &key, "Link", name);
                                let document = state.frappe_current_document.clone();
                                refresh_frappe_form(&app, &mut state, &document);
                            }
                        } else {
                            dispatch_navigation_target(&app, &mut state, &mut desk,
                                WorkspaceNavigationTarget::DocumentForm { doctype, name: name.to_owned() });
                        }
                    }
                }
                Err(err) => show_alert(err, "red"),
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
    mut draft: Option<Value>,
) {
    if doctype == "Stock Entry" && stock_entry::legacy_tracking_preferred(state.frappe_boot.as_ref()) {
        if let Some(items) = draft.as_mut().and_then(|doc| doc["items"].as_array_mut()) {
            for row in items {
                stock_entry::inherit_tracking_preference(row, true);
            }
        }
    }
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
    let view = FormView::capture(desk, app.get_current_screen());
    let target = doctype.clone();
    spawn_erp(app.as_weak(), move || {
        khitmee_erp::views::retry_when_busy(|| client.doctype_metadata(&target))
            .map_err(|err| friendly_message(err.as_ref()))
    }, move |app, result| {
        let Some((state, desk)) = active_session(view.session) else { return };
        let mut desk = desk.borrow_mut();
        if !view.is_current(&desk, app.get_current_screen()) || desk.write.state.quick_entry.open {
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
