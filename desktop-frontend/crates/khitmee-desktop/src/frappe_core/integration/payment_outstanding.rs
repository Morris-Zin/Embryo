use super::*;
use crate::frappe_write::{
    child_table::{add_child_row, delete_child_row},
    state::QuickEntryState,
};
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{json, Value};

use super::accounting_dimensions::GET_DIMENSIONS as DIMENSIONS;
const OUTSTANDING: &str = "erpnext.accounts.doctype.payment_entry.payment_entry.get_outstanding_reference_documents";
const INVOICES: &str = "Get Outstanding Invoices";
const ORDERS: &str = "Get Outstanding Orders";
const ACCOUNT_PROMPT: &str = "Please Specify Account";
const EXCHANGE_ACCOUNT: &str = "exchange_gain_loss_account";
const DEDUCTION: &str = "Payment Entry Deduction";

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, key: &str) -> bool {
    let label = match key {
        "get_outstanding_invoices" => INVOICES,
        "get_outstanding_orders" => ORDERS,
        _ => return false,
    };
    let Some(client) = state.erp_client.clone().filter(|_| {
        state.frappe_current_document_payload.as_ref().is_some_and(|doc| doc["docstatus"] == 0)
            && !desk.write.state.quick_entry.open
    }) else {
        return true;
    };
    let zone = state
        .frappe_boot
        .as_ref()
        .and_then(|boot| boot["time_zone"]["user"].as_str().or(boot["time_zone"]["system"].as_str())?.parse().ok())
        .unwrap_or(chrono_tz::UTC);
    let now: chrono::DateTime<chrono::Utc> = std::time::SystemTime::now().into();
    let today = now.with_timezone(&zone).date_naive();
    let dimensions = state.desk_loads.form_extras.as_ref().and_then(|extras| extras.dimensions.as_ref())
        .map(|dimensions| dimensions.fields.clone());
    spawn_form_operation(
        app,
        desk,
        move || match dimensions {
            Some(fields) => Ok(fields),
            None => client.post_method(DIMENSIONS, &json!({"with_cost_center_and_project": "true"}))
                .map(|response| response[0].as_array().cloned().unwrap_or_default()),
        },
        move |app, _, desk, result| {
            let dimensions = match result {
                Ok(dimensions) => dimensions,
                Err(error) => {
                    show_alert(friendly_message(error.as_ref()), "red");
                    return;
                }
            };
            let mut prompt = QuickEntryState {
                open: true,
                doctype: "Payment Entry".into(),
                draft_doc: json!({}),
                ..Default::default()
            };
            prompt.fields = [
                ("from_posting_date", "Posting Date From", "Date"),
                ("to_posting_date", "Posting Date To", "Date"),
                ("from_due_date", "Due Date From", "Date"),
                ("to_due_date", "Due Date To", "Date"),
                ("outstanding_amt_greater_than", "Greater Than Amount", "Float"),
                ("outstanding_amt_less_than", "Less Than Amount", "Float"),
            ]
            .into_iter()
            .map(|(key, label, kind)| field(key, label, kind, ""))
            .collect();
            for dimension in dimensions {
                let Some(doctype) = dimension["document_type"].as_str().filter(|kind| *kind != "Project") else {
                    continue;
                };
                let key = dimension["fieldname"].as_str().filter(|key| !key.is_empty()).unwrap_or(doctype);
                prompt.fields.push(field(key, dimension["label"].as_str().unwrap_or(doctype), "Link", doctype));
            }
            prompt.fields.push(field("allocate_payment_amount", "Allocate Payment Amount", "Check", ""));
            prompt.update_field("from_posting_date", &(today - chrono::Days::new(30)).to_string());
            prompt.update_field("to_posting_date", &today.to_string());
            prompt.update_field("outstanding_amt_greater_than", "0");
            prompt.update_field("allocate_payment_amount", "1");
            desk.write.state.quick_entry = prompt;
            app.set_payment_outstanding_action(label.into());
            sync_write_dialogs_to_ui(app, desk);
        },
    );
    true
}

fn field(key: &str, label: &str, kind: &str, options: &str) -> DialogFieldSpec {
    DialogFieldSpec {
        key: key.into(),
        label: label.into(),
        fieldtype: kind.into(),
        options: options.into(),
        value: String::new(),
        required: false,
        checked: false,
        read_only: false,
        description: String::new(),
    }
}

pub(super) fn submit(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let action = app.get_payment_outstanding_action();
    if action == ACCOUNT_PROMPT {
        submit_exchange_account(app, state, desk);
        return;
    }
    let dialog = &mut desk.write.state.quick_entry;
    if !dialog.open || app.get_frappe_form_busy() {
        return;
    }
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone())
    else {
        return;
    };
    let mut filters = dialog.draft_doc.as_object().cloned().unwrap_or_default();
    filters.retain(|_, value| !value.is_null() && !value.as_str().is_some_and(|s| s.trim().is_empty()));
    let from = filters.get("from_posting_date").and_then(Value::as_str);
    let to = filters.get("to_posting_date").and_then(Value::as_str);
    let error = match (from, to) {
        (Some(_), None) => "Error: to posting date is mandatory field",
        (Some(from), Some(to)) if from > to => "Posting Date: from posting date must be less than to posting date",
        _ => "",
    };
    if !error.is_empty() {
        dialog.error_message = error.into();
        sync_write_dialogs_to_ui(app, desk);
        return;
    }
    desk.payment_allocate.set(filters.get("allocate_payment_amount").and_then(Value::as_i64));
    dialog.close();
    app.set_payment_outstanding_action("".into());
    desk.write.dismiss_link_popup();
    sync_write_dialogs_to_ui(app, desk);
    doc["references"] = json!([]);
    doc.as_object_mut().unwrap().remove("cost_center");
    if let Some(cost_center) = filters.get("cost_center") {
        doc["cost_center"] = cost_center.clone();
    }
    apply(app, state, doc.clone());
    if !crate::frappe_core::form::frappe_truthy(doc.get("party")) {
        return;
    }
    let currency = crate::frappe_core::boot::frappe_company_currency(state.frappe_boot.as_ref(), &doc).map(str::to_owned);
    let child = state
        .frappe_metadata
        .get("Payment Entry")
        .and_then(|meta| extract_doctype_meta(meta, "Payment Entry Reference"));
    let invoices = action == INVOICES;
    spawn_form_operation(
        app,
        desk,
        move || {
            let base_changed = fetch(&client, &mut doc, filters, invoices, currency, child.as_ref())?;
            Ok::<_, String>((doc, base_changed))
        },
        |app, state, desk, result| match result {
            Ok((mut doc, base_changed)) => {
                let round = BaseAmountRound::for_payment(state);
                let needs_account = base_changed && !sync_exchange_deduction(state, &mut doc, &round, None);
                update_totals(&mut doc, &round);
                apply(app, state, doc);
                if needs_account {
                    open_exchange_account_prompt(app, desk, false);
                }
            }
            Err(error) => show_alert(error, "red"),
        },
    );
}

fn apply(app: &AppWindow, state: &mut PilotState, doc: Value) {
    state.frappe_current_document_payload = Some(doc);
    state.frappe_form_dirty = true;
    app.set_frappe_form_dirty(true);
    repaint_frappe_form(app, state);
}

fn fetch(
    client: &ErpClient,
    doc: &mut Value,
    filters: serde_json::Map<String, Value>,
    invoices: bool,
    currency: Option<String>,
    child: Option<&Value>,
) -> Result<bool, String> {
    let receive = doc["payment_type"] == "Receive";
    let pay = doc["payment_type"] == "Pay";
    let mut args = serde_json::Map::new();
    for key in ["posting_date", "company", "party_type", "payment_type", "party"] {
        if let Some(value) = doc.get(key) {
            args.insert(key.into(), value.clone());
        }
    }
    if let Some(account) = doc.get(if receive { "paid_from" } else { "paid_to" }) {
        args.insert("party_account".into(), account.clone());
    }
    let allocate = filters["allocate_payment_amount"].clone();
    args.extend(filters);
    args.insert(if invoices { "get_outstanding_invoices" } else { "get_orders_to_be_billed" }.into(), json!(true));
    if frappe_boolish(doc.get("book_advance_payments_in_separate_party_account")) {
        args.insert("book_advance_payments_in_separate_party_account".into(), json!(true));
    }
    let response = client
        .post_method(OUTSTANDING, &json!({"args": Value::Object(args).to_string()}))
        .map_err(|err| friendly_message(err.as_ref()))?;
    let currency = currency.or_else(|| client.company_currency(doc["company"].as_str().unwrap_or_default()));
    let in_company_currency = doc[if receive { "paid_from_account_currency" } else { "paid_to_account_currency" }]
        .as_str()
        == currency.as_deref();
    let mut net = 0.0;
    for source in response.as_array().into_iter().flatten() {
        let index = add_child_row(doc, "references", "Payment Entry Reference", child);
        let row = &mut doc["references"][index];
        row["name"] = khitmee_erp::write_path::local_doc_name("Payment Entry Reference", index + 1).into();
        if let Some(owner) = doc.get("owner").cloned() {
            doc["references"][index]["owner"] = owner;
        }
        let row = &mut doc["references"][index];
        for (target, key) in [
            ("reference_doctype", "voucher_type"),
            ("reference_name", "voucher_no"),
            ("due_date", "due_date"),
            ("total_amount", "invoice_amount"),
            ("outstanding_amount", "outstanding_amount"),
            ("bill_no", "bill_no"),
            ("payment_term", "payment_term"),
            ("payment_term_outstanding", "payment_term_outstanding"),
            ("allocated_amount", "allocated_amount"),
            ("account", "account"),
            ("exchange_rate", "exchange_rate"),
        ] {
            if let Some(value) = source.get(key) {
                row[target] = value.clone();
            } else {
                row.as_object_mut().unwrap().remove(target);
            }
        }
        if in_company_currency {
            row["exchange_rate"] = json!(1);
        }
        if !matches!(source["voucher_type"].as_str(), Some("Sales Order" | "Purchase Order")) {
            net += number(&source["outstanding_amount"]);
        }
    }
    let standard_direction = (receive && doc["party_type"] == "Customer")
        || (pay && matches!(doc["party_type"].as_str(), Some("Supplier" | "Employee")));
    let base_amounts = |doc: &Value| (number(&doc["base_paid_amount"]), number(&doc["base_received_amount"]));
    let before = base_amounts(doc);
    if standard_direction && net > 0.0 && number(&doc["paid_amount"]) == 0.0 {
        doc["paid_amount"] = json!(net);
        doc["base_paid_amount"] = json!(net * number(&doc["source_exchange_rate"]));
        if doc["paid_from_account_currency"] == doc["paid_to_account_currency"] {
            doc["received_amount"] = json!(net);
            doc["base_received_amount"] = doc["base_paid_amount"].clone();
            if number(&doc["source_exchange_rate"]) != 0.0 {
                doc["target_exchange_rate"] = doc["source_exchange_rate"].clone();
            }
        } else if number(&doc["received_amount"]) == 0.0 {
            doc["base_received_amount"] = doc["base_paid_amount"].clone();
            let rate = exchange_rate(doc, "paid_to_account_currency", "target_exchange_rate", currency.as_deref());
            if rate != 0.0 {
                doc["received_amount"] = json!(number(&doc["base_paid_amount"]) / rate);
            }
        }
        if receive || (pay && number(&doc["received_amount"]) != 0.0) {
            allocate_references(client, doc, receive, &allocate, true)?;
        }
    } else if !standard_direction && net < 0.0 && number(&doc["received_amount"]) == 0.0 {
        doc["received_amount"] = json!(-net);
        doc["base_received_amount"] = json!(-net * number(&doc["target_exchange_rate"]));
        if number(&doc["paid_amount"]) == 0.0 {
            doc["base_paid_amount"] = doc["base_received_amount"].clone();
            let rate = exchange_rate(doc, "paid_from_account_currency", "source_exchange_rate", currency.as_deref());
            if rate != 0.0 {
                doc["paid_amount"] = json!(number(&doc["base_received_amount"]) / rate);
            }
        }
        if receive || pay {
            allocate_references(client, doc, receive, &allocate, true)?;
        }
    }
    if let Some(allocated) = allocate_references(client, doc, receive, &allocate, false)? {
        doc["references"] = allocated;
    }
    Ok(base_amounts(doc) != before)
}

pub(in crate::frappe_core) fn save_pending_amount(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers,
) -> bool {
    let pending = app.get_pending_payment_amount_edit();
    let kind = match pending.field.as_str() {
        "paid_amount" | "received_amount" => "Currency",
        "source_exchange_rate" | "target_exchange_rate" => "Float",
        _ => return false,
    };
    app.set_pending_payment_amount_edit(Default::default());
    edit_amount(app, state, desk, pending.field.as_str(), kind, pending.value.as_str(), true)
}

pub(super) fn edit_amount(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, key: &str, fieldtype: &str, value: &str,
    save_after: bool,
) -> bool {
    if active_frappe_doctype(state) != "Payment Entry"
        || !matches!(key, "paid_amount" | "received_amount" | "source_exchange_rate" | "target_exchange_rate")
    {
        return false;
    }
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone()) else {
        return false;
    };
    if app.get_frappe_form_busy() {
        return true;
    }
    if !super::super::form::set_edited_field(&mut doc, key, fieldtype, value) {
        return !save_after;
    }
    let key = key.to_owned();
    let currency = crate::frappe_core::boot::frappe_company_currency(state.frappe_boot.as_ref(), &doc)
        .map(str::to_owned);
    let allocate = desk.payment_allocate.get().map_or(json!(true), |flag| json!(flag));
    spawn_form_operation(app, desk, move || {
        let recalculate = refresh_payment_amount(&client, &mut doc, &key, &allocate, currency.as_deref())?;
        Ok::<_, String>((doc, recalculate))
    }, move |app, state, desk, result| match result {
        Ok((mut doc, recalculate)) => {
            let needs_account = if recalculate {
                let round = BaseAmountRound::for_payment(state);
                let needs_account = !sync_exchange_deduction(state, &mut doc, &round, None);
                update_totals(&mut doc, &round);
                needs_account
            } else {
                false
            };
            apply(app, state, doc);
            if needs_account {
                open_exchange_account_prompt(app, desk, save_after);
            } else if save_after {
                super::super::form::save_frappe_form(app, state, desk);
            }
        }
        Err(error) => {
            repaint_frappe_form(app, state);
            show_frappe_form_error(app, "Update field", &error);
        }
    });
    true
}

fn refresh_payment_amount(
    client: &ErpClient, doc: &mut Value, key: &str, allocate: &Value, company_currency: Option<&str>,
) -> Result<bool, String> {
    let paid_before = number(&doc["paid_amount"]);
    let received_before = number(&doc["received_amount"]);
    let from_paid = matches!(key, "paid_amount" | "source_exchange_rate");
    let rate_edit = matches!(key, "source_exchange_rate" | "target_exchange_rate");
    let (amount, rate, base, currency, other_amount, other_rate, other_base, other_currency) = if from_paid {
        ("paid_amount", "source_exchange_rate", "base_paid_amount", "paid_from_account_currency",
         "received_amount", "target_exchange_rate", "base_received_amount", "paid_to_account_currency")
    } else {
        ("received_amount", "target_exchange_rate", "base_received_amount", "paid_to_account_currency",
         "paid_amount", "source_exchange_rate", "base_paid_amount", "paid_from_account_currency")
    };
    let same_currency = doc[currency] == doc[other_currency];
    let primary_amount = number(&doc[amount]);
    let primary_rate = number(&doc[rate]);
    if rate_edit && (primary_amount == 0.0 || primary_rate == 0.0) {
        return Ok(false);
    }
    let base_amount = primary_amount * primary_rate;
    doc[base] = json!(base_amount);
    if same_currency && (rate_edit || from_paid) {
        doc[other_amount] = doc[amount].clone();
        if primary_rate != 0.0 {
            doc[other_rate] = doc[rate].clone();
        }
        doc[other_base] = doc[base].clone();
    } else if rate_edit || number(&doc[other_amount]) == 0.0 {
        let configured_rate = number(&doc[other_rate]);
        let is_company_currency = company_currency.is_some_and(|home| doc[other_currency] == home);
        let other_rate = if is_company_currency && (!rate_edit || configured_rate == 0.0) {
            1.0
        } else {
            configured_rate
        };
        doc[other_base] = doc[base].clone();
        if other_rate != 0.0 {
            doc[other_amount] = json!(base_amount / other_rate);
        }
    }
    let receive = doc["payment_type"] == "Receive";
    let pay = doc["payment_type"] == "Pay";
    let allocate_changed = (receive && (key == "paid_amount" || number(&doc["paid_amount"]) != paid_before))
        || (pay && (key == "received_amount" || number(&doc["received_amount"]) != received_before));
    if allocate_changed {
        if let Some(references) = allocate_references(client, doc, receive, allocate, true)? {
            doc["references"] = references;
        }
    }
    Ok(true)
}

fn allocate_references(
    client: &ErpClient,
    doc: &Value,
    receive: bool,
    allocate: &Value,
    changed: bool,
) -> Result<Option<Value>, String> {
    let paid = number(&doc[if receive { "paid_amount" } else { "received_amount" }]);
    let args = json!({"paid_amount": paid, "paid_amount_change": changed, "allocate_payment_amount": allocate});
    let response = client
        .post_method(
            "run_doc_method",
            &json!({
                "method": "allocate_amount_to_references", "docs": doc.to_string(), "args": args.to_string(),
                "paid_amount": paid, "paid_amount_change": changed, "allocate_payment_amount": allocate,
            }),
        )
        .map_err(|err| friendly_message(err.as_ref()))?;
    Ok(response["docs"][0].get("references").cloned())
}

fn exchange_rate(doc: &Value, account: &str, rate: &str, currency: Option<&str>) -> f64 {
    if doc[account].as_str() == currency {
        1.0
    } else {
        number(&doc[rate])
    }
}

fn number(value: &Value) -> f64 {
    value.as_f64().or_else(|| value.as_str()?.parse().ok()).unwrap_or_default()
}

struct BaseAmountRound {
    precision: usize,
    method: String,
}

impl BaseAmountRound {
    fn for_payment(state: &PilotState) -> Self {
        Self {
            precision: state.sysdefaults.currency_precision.min(15),
            method: state.frappe_boot.as_ref().and_then(|boot| boot["sysdefaults"]["rounding_method"].as_str())
                .unwrap_or_default().into(),
        }
    }

    fn apply(&self, value: f64) -> f64 {
        let multiplier = 10_f64.powi(self.precision as i32);
        let scaled = value.abs() * multiplier;
        let epsilon = 2_f64.powf(scaled.log2() - 52.0);
        let rounded = match self.method.as_str() {
            "Banker's Rounding" if (scaled.fract() - 0.5).abs() < epsilon.min(0.5) => {
                scaled.floor() + scaled.floor() % 2.0
            }
            "Banker's Rounding" => scaled.round(),
            "Commercial Rounding" => (scaled + if epsilon < 0.25 { epsilon } else { 0.0 }).round(),
            _ => {
                let adjusted = (scaled * 1e8).round() / 1e8;
                if self.precision == 0 {
                    adjusted.round_ties_even()
                } else {
                    adjusted.round()
                }
            }
        };
        (rounded / multiplier).copysign(value)
    }
}

fn sync_exchange_deduction(
    state: &PilotState,
    doc: &mut Value,
    base_round: &BaseAmountRound,
    selected_account: Option<&str>,
) -> bool {
    let meta = state.frappe_metadata.get("Payment Entry").and_then(|meta| extract_doctype_meta(meta, DEDUCTION));
    let precision = meta.as_ref().into_iter().flat_map(frappe_fields)
        .find(|field| field["fieldname"] == "amount")
        .and_then(|field| match &field["precision"] {
            Value::String(precision) => precision.parse::<u64>().ok(),
            precision => precision.as_u64().filter(|precision| *precision > 0),
        })
        .map(|precision| precision.min(15) as usize)
        .unwrap_or(base_round.precision);
    let round = BaseAmountRound { precision, method: base_round.method.clone() };
    let amount = round.apply(number(&doc["base_paid_amount"]) - number(&doc["base_received_amount"]));
    let existing = doc["deductions"].as_array().into_iter().flatten()
        .position(|row| frappe_boolish(row.get("is_exchange_gain_loss")));
    if amount == 0.0 {
        if let Some(index) = existing {
            delete_child_row(doc, "deductions", index);
        }
        return true;
    }
    let index = if let Some(index) = existing {
        index
    } else {
        let company = state.frappe_boot.as_ref().and_then(|boot| boot["docs"].as_array())
            .into_iter().flatten().find(|company| company["doctype"] == ":Company" && company["name"] == doc["company"])
            .unwrap_or(&Value::Null);
        let Some(account) = selected_account.or_else(|| company[EXCHANGE_ACCOUNT].as_str())
            .filter(|value| !value.is_empty()) else { return false };
        let index = add_child_row(doc, "deductions", DEDUCTION, meta.as_ref());
        let owner = doc.get("owner").cloned();
        let row = &mut doc["deductions"][index];
        row["name"] = khitmee_erp::write_path::local_doc_name(DEDUCTION, index + 1).into();
        if let Some(owner) = owner {
            row["owner"] = owner;
        }
        row["account"] = account.into();
        if let Some(cost_center) = company.get("cost_center") {
            row["cost_center"] = cost_center.clone();
        }
        row["is_exchange_gain_loss"] = json!(1);
        index
    };
    doc["deductions"][index]["amount"] = json!(amount);
    true
}

fn open_exchange_account_prompt(app: &AppWindow, desk: &mut FullDeskControllers, save_after: bool) {
    desk.payment_save_after_account = save_after;
    let mut account = field(EXCHANGE_ACCOUNT, "Exchange Gain Loss Account", "Link", "Account");
    account.required = true;
    desk.write.state.quick_entry = QuickEntryState {
        open: true,
        doctype: "Payment Entry".into(),
        draft_doc: json!({}),
        fields: vec![account],
        ..Default::default()
    };
    app.set_payment_outstanding_action(ACCOUNT_PROMPT.into());
    sync_write_dialogs_to_ui(app, desk);
}

pub(super) fn account_prompt_filters(app: &AppWindow, doc: Option<&Value>, key: &str) -> Option<Value> {
    (app.get_payment_outstanding_action() == ACCOUNT_PROMPT && key == EXCHANGE_ACCOUNT)
        .then(|| json!({"company": doc.and_then(|doc| doc.get("company"))}))
}

fn submit_exchange_account(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let dialog = &mut desk.write.state.quick_entry;
    let Some(account) = dialog.draft_doc[EXCHANGE_ACCOUNT].as_str().filter(|account| !account.is_empty()) else {
        dialog.error_message = "Exchange Gain Loss Account is required".into();
        sync_write_dialogs_to_ui(app, desk);
        return;
    };
    let Some(mut doc) = state.frappe_current_document_payload.clone() else { return };
    let round = BaseAmountRound::for_payment(state);
    sync_exchange_deduction(state, &mut doc, &round, Some(account));
    update_totals(&mut doc, &round);
    dialog.close();
    app.set_payment_outstanding_action("".into());
    desk.write.dismiss_link_popup();
    sync_write_dialogs_to_ui(app, desk);
    apply(app, state, doc);
    if std::mem::take(&mut desk.payment_save_after_account) {
        super::super::form::save_frappe_form(app, state, desk);
    }
}

fn update_totals(doc: &mut Value, round: &BaseAmountRound) {
    let receive = doc["payment_type"] == "Receive";
    let pay = doc["payment_type"] == "Pay";
    let rate = if receive {
        number(&doc["source_exchange_rate"])
    } else if pay {
        number(&doc["target_exchange_rate"])
    } else {
        1.0
    };
    let (total, base) = doc["references"].as_array().into_iter().flatten().fold((0.0, 0.0), |(total, base), row| {
        let allocated = number(&row["allocated_amount"]);
        (total + allocated, base + round.apply(allocated * rate))
    });
    let (deductions, ordinary) =
        doc["deductions"].as_array().into_iter().flatten().fold((0.0, 0.0), |(sum, ordinary), row| {
            let amount = number(&row["amount"]);
            (sum + amount, ordinary + if frappe_boolish(row.get("is_exchange_gain_loss")) { 0.0 } else { amount })
        });
    let included: f64 = doc["taxes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| frappe_boolish(row.get("included_in_paid_amount")))
        .map(|row| number(&row["base_tax_amount"]) * if row["add_deduct_tax"] == "Add" { 1.0 } else { -1.0 })
        .sum();
    let (paid, received) = (number(&doc["base_paid_amount"]), number(&doc["base_received_amount"]));
    let available = if receive {
        paid + ordinary
    } else if pay {
        received - ordinary
    } else {
        0.0
    };
    let unallocated =
        if base.abs() < available && rate != 0.0 { (available - base.abs() - included) / rate } else { 0.0 };
    let party = base.abs() + unallocated * rate;
    let difference = if receive {
        party - received
    } else if pay {
        paid - party
    } else {
        paid - received
    };
    doc["total_allocated_amount"] = json!(total.abs());
    doc["base_total_allocated_amount"] = json!(base.abs());
    doc["unallocated_amount"] = json!(unallocated);
    doc["difference_amount"] = json!(difference - deductions + number(&doc["base_total_taxes_and_charges"]));
}

#[cfg(test)]
mod tests {
    use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
    use super::*;

    #[test]
    fn party_refresh_payment_amount_and_rate_edits_reconcile_exchange_deductions() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route != "POST /api/method/run_doc_method" {
                    return DeskReply::json(json!({"message": {}}));
                }
                let payload: Value = serde_json::from_str(&request.body).unwrap();
                assert_eq!(payload["method"], "allocate_amount_to_references");
                let doc: Value = serde_json::from_str(payload["docs"].as_str().unwrap()).unwrap();
                assert_eq!(doc["base_paid_amount"], json!(120.0));
                assert_eq!(doc["base_received_amount"], 110);
                let args: Value = serde_json::from_str(payload["args"].as_str().unwrap()).unwrap();
                assert_eq!(args, json!({
                    "paid_amount": 120.0, "paid_amount_change": true, "allocate_payment_amount": true,
                }));
                DeskReply::json(json!({"docs":[{"references":[{"allocated_amount":100}]}]}))
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Payment Entry".into(), name: "PE-1".into(),
            });
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Payment Entry".into();
                state.frappe_current_document = "PE-1".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype": "Payment Entry", "name": "PE-1", "docstatus": 0, "company": "Co",
                    "payment_type": "Receive", "party": "Customer",
                    "paid_amount": 110, "received_amount": 55, "source_exchange_rate": 1, "target_exchange_rate": 2,
                    "base_paid_amount": 110, "base_received_amount": 110, "paid_from_account_currency": "MMK",
                    "paid_to_account_currency": "USD", "references": [{"allocated_amount": 90}], "deductions": [],
                }));
                state.frappe_boot = Some(json!({"docs": [{
                    "doctype": ":Company", "name": "Co", "default_currency": "MMK",
                    "exchange_gain_loss_account": "Exchange", "cost_center": "Main",
                }]}));
            }
            let payload = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
            let edit = |key: &str, kind: &str, value: &str| {
                assert!(super::super::desk_writes::edit_transaction_header(
                    &fixture.app, &fixture.state.borrow(), &fixture.desk.borrow(), key, kind, value,
                ));
                events.until(key, || !fixture.app.get_frappe_form_busy());
            };

            edit("paid_amount", "Currency", "120");
            assert_eq!(payload()["deductions"][0]["account"], "Exchange");
            assert_eq!(payload()["deductions"][0]["cost_center"], "Main");
            assert_eq!(payload()["deductions"][0]["amount"], json!(10.0));
            assert_eq!(payload()["references"][0]["allocated_amount"], 100);
            assert!(fixture.state.borrow().frappe_form_dirty);

            edit("received_amount", "Currency", "65");
            assert_eq!(payload()["deductions"].as_array().unwrap().len(), 1);
            assert_eq!(payload()["deductions"][0]["amount"], json!(-10.0));

            edit("source_exchange_rate", "Float", "1.5");
            assert_eq!(payload()["received_amount"], json!(90.0));
            assert_eq!(payload()["deductions"], json!([]));

            fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["payment_type"] = json!("Pay");
            edit("target_exchange_rate", "Float", "3");
            assert_eq!(payload()["paid_amount"], json!(180.0));
            assert_eq!(payload()["deductions"], json!([]));
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.iter().filter(|request| request.route == "POST /api/method/run_doc_method").count(), 1);
        });
    }

    #[test]
    fn party_refresh_save_flushes_the_focused_amount_before_savedocs() {
        use super::super::desktop_test_support::click_element;
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::{Key, PointerEventButton, WindowEvent};

        run_ui(|events| {
            const ALLOCATE: &str = "POST /api/method/run_doc_method";
            const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";
            let server = DeskServer::new(|request| match request.route.as_str() {
                ALLOCATE => {
                    let payload: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(payload["method"], "allocate_amount_to_references");
                    let args: Value = serde_json::from_str(payload["args"].as_str().unwrap()).unwrap();
                    assert_eq!(args["paid_amount"].as_f64(), Some(120.0));
                    DeskReply::json(json!({"docs":[{"references":[{"allocated_amount":100}]}]}))
                }
                SAVE => {
                    assert!(request.body.contains("%22paid_amount%22%3A120.0%2C"));
                    assert!(request.body.contains("%22amount%22%3A10.0%2C"));
                    assert!(request.body.contains("%22allocated_amount%22%3A100%7D"));
                    DeskReply::json(json!({"docs":[{"doctype":"Payment Entry","name":"PE-SAVE"}]}))
                }
                _ => DeskReply::json(json!({"message":{}})),
            });
            let fixture = DeskFixture::signed_in(&server.url, Route::Form {
                doctype: "Payment Entry".into(), name: "PE-SAVE".into(),
            });
            let app = &fixture.app;
            apply_router_route(app, fixture.desk.borrow().router.current(), false, false);
            app.window().set_size(slint::LogicalSize::new(1440.0, 1000.0));
            app.show().unwrap();
            {
                let mut state = fixture.state.borrow_mut();
                state.frappe_doctypes[0] = "Payment Entry".into();
                state.frappe_current_document = "PE-SAVE".into();
                state.frappe_current_document_payload = Some(json!({
                    "doctype":"Payment Entry", "name":"PE-SAVE", "docstatus":0, "company":"Co",
                    "payment_type":"Receive", "party":"Customer", "paid_amount":100, "received_amount":55,
                    "base_paid_amount":100, "base_received_amount":110, "source_exchange_rate":1, "target_exchange_rate":2,
                    "paid_from_account_currency":"MMK", "paid_to_account_currency":"USD",
                    "references":[{"allocated_amount":90}], "deductions":[],
                }));
                state.frappe_boot = Some(json!({"user":{"name":"Administrator","can_write":["Payment Entry"]},
                    "docs":[{"doctype":":Company","name":"Co","default_currency":"MMK","exchange_gain_loss_account":"Exchange"}]}));
                state.frappe_metadata.insert("Payment Entry".into(), json!({"docs":[{
                    "doctype":"DocType","name":"Payment Entry",
                    "fields":[{"fieldtype":"Currency","fieldname":"paid_amount","label":"Paid Amount"}],
                }]}));
                state.desk_loads.form_extras = Some(Default::default());
                repaint_frappe_form(app, &mut state);
            }
            app.on_frappe_primary_action({
                let weak = app.as_weak();
                let state = fixture.state.clone();
                let desk = fixture.desk.clone();
                move || super::super::super::form::save_frappe_form(
                    &weak.unwrap(), &mut state.borrow_mut(), &mut desk.borrow_mut(),
                )
            });
            let input = ElementHandle::find_by_accessible_label(app, "Paid Amount")
                .find(|element| element.accessible_role() == Some(AccessibleRole::TextInput))
                .expect("paid-amount editor");
            let origin = input.absolute_position();
            let size = input.size();
            let position = slint::LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
            let button = PointerEventButton::Left;
            let window = app.window();
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            assert_eq!(input.testable_property_value("test-keyboard-focused").as_deref(), Some("true"));
            window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
            window.dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
            window.dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
            window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
            window.dispatch_event(WindowEvent::KeyPressed { text: "120".into() });
            let pending = app.get_pending_payment_amount_edit();
            assert_eq!(pending.field, "paid_amount");
            assert_eq!(pending.value, "120");
            assert!(!fixture.state.borrow().frappe_form_dirty);

            click_element(app, "Save document");
            events.until("payment saved after the pending edit", || app.get_frappe_banner_text() == "Saved");
            assert!(app.get_pending_payment_amount_edit().field.is_empty());
            let requests = server.requests.lock().unwrap();
            let writes: Vec<_> = requests.iter().map(|request| request.route.as_str())
                .filter(|route| matches!(*route, ALLOCATE | SAVE)).collect();
            assert_eq!(writes, [ALLOCATE, SAVE]);
        });
    }

    #[test]
    fn payment_outstanding_filters_allocate_references_and_update_totals() {
        run_ui(|events| {
            for (action, flag, voucher, allocate) in [
                ("get_outstanding_invoices", "get_outstanding_invoices", "Sales Invoice", 1),
                ("get_outstanding_orders", "get_orders_to_be_billed", "Sales Order", 0),
            ] {
                let server = DeskServer::new(move |request| {
                    if request.route.ends_with(DIMENSIONS) {
                        DeskReply::json(json!({"message": [[
                            {"document_type": "Project", "fieldname": "project"},
                            {"document_type": "Cost Center", "fieldname": "cost_center"},
                            {"document_type": "Branch", "fieldname": "branch", "label": "Branch"}
                        ], {}]}))
                    } else if request.route.ends_with(OUTSTANDING) {
                        DeskReply::json(json!({"message": [{
                            "voucher_type": voucher, "voucher_no": "REF-1", "invoice_amount": 120,
                            "outstanding_amount": 100, "due_date": "2026-12-12", "exchange_rate": 3,
                            "payment_term": "Net 30", "payment_term_outstanding": 100, "account": "Debtors"
                        }]}))
                    } else if request.route == "POST /api/method/run_doc_method" {
                        let body: Value = serde_json::from_str(&request.body).unwrap();
                        let mut doc: Value = serde_json::from_str(body["docs"].as_str().unwrap()).unwrap();
                        doc["references"][0]["allocated_amount"] = json!(allocate * 100);
                        DeskReply::json(json!({"docs": [doc]}))
                    } else {
                        DeskReply::json(json!({"message": {}}))
                    }
                });
                let fixture = DeskFixture::signed_in(
                    &server.url,
                    Route::Form { doctype: "Payment Entry".into(), name: "PAY-1".into() },
                );
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Payment Entry".into()];
                    state.frappe_current_document = "PAY-1".into();
                    state.frappe_boot = Some(json!({"docs": [
                        {"doctype": ":Company", "name": "Test", "default_currency": "USD"}
                    ]}));
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Payment Entry", "name": "PAY-1", "docstatus": 0,
                        "posting_date": "2026-12-08", "company": "Test", "party_type": "Customer",
                        "payment_type": "Receive", "party": "P-1", "paid_from": "Debtors",
                        "paid_from_account_currency": "USD", "source_exchange_rate": 1,
                        "target_exchange_rate": 1, "paid_amount": 115, "received_amount": 110,
                        "base_paid_amount": 115, "base_received_amount": 110,
                        "deductions": [], "taxes": [], "references": [{"reference_name": "OLD"}],
                        "book_advance_payments_in_separate_party_account": 1
                    }));
                }
                app.invoke_frappe_action_selected(action.into());
                events.until("outstanding filters", || app.get_quick_entry_open());
                let fields = app.get_quick_entry_fields();
                let value = |key| fields.iter().find(|field| field.key == key).unwrap().value;
                let since = chrono::NaiveDate::parse_from_str(&value("from_posting_date"), "%Y-%m-%d").unwrap();
                let until = chrono::NaiveDate::parse_from_str(&value("to_posting_date"), "%Y-%m-%d").unwrap();
                assert_eq!((until - since).num_days(), 30);
                assert_eq!(value("allocate_payment_amount"), "1");
                assert!(!fields.iter().any(|field| field.key == "project"));
                for (key, value) in [
                    ("from_posting_date", "2026-11-08"),
                    ("to_posting_date", "2026-12-08"),
                    ("to_due_date", "2026-12-14"),
                    ("cost_center", "Main"),
                    ("branch", "East"),
                    ("allocate_payment_amount", if allocate == 1 { "1" } else { "0" }),
                ] {
                    app.invoke_quick_entry_field_edited(key.into(), value.into());
                }
                app.invoke_quick_entry_save_clicked();
                events.until("allocation response", || !app.get_frappe_form_busy());
                let log = server.requests.lock().unwrap();
                let requests: Vec<_> = log
                    .iter()
                    .filter(|req| {
                        req.route.ends_with(DIMENSIONS)
                            || req.route.ends_with(OUTSTANDING)
                            || req.route.ends_with("/run_doc_method")
                    })
                    .collect();
                assert_eq!(requests.len(), 3);
                assert_eq!(requests[0].route, format!("POST /api/method/{DIMENSIONS}"));
                assert_eq!(requests[1].route, format!("POST /api/method/{OUTSTANDING}"));
                let body: Value = serde_json::from_str(&requests[1].body).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(body["args"].as_str().unwrap()).unwrap(),
                    json!({
                        "posting_date": "2026-12-08", "company": "Test", "party_type": "Customer",
                        "payment_type": "Receive", "party": "P-1", "party_account": "Debtors",
                        "from_posting_date": "2026-11-08", "to_posting_date": "2026-12-08",
                        "to_due_date": "2026-12-14", "outstanding_amt_greater_than": 0.0,
                        "cost_center": "Main", "branch": "East", "allocate_payment_amount": allocate,
                        "book_advance_payments_in_separate_party_account": true, (flag): true,
                    })
                );
                assert_eq!(requests[2].route, "POST /api/method/run_doc_method");
                let allocation: Value = serde_json::from_str(&requests[2].body).unwrap();
                assert_eq!(allocation["method"], "allocate_amount_to_references");
                assert_eq!(
                    serde_json::from_str::<Value>(allocation["args"].as_str().unwrap()).unwrap(),
                    json!({"paid_amount": 115.0, "paid_amount_change": false, "allocate_payment_amount": allocate})
                );
                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["references"].as_array().unwrap().len(), 1);
                let row = &doc["references"][0];
                assert_eq!(row["reference_name"], "REF-1");
                assert_eq!(row["reference_doctype"], voucher);
                assert_eq!(row["total_amount"], 120);
                assert_eq!(row["outstanding_amount"], 100);
                assert_eq!(row["payment_term"], "Net 30");
                assert_eq!(row["exchange_rate"], 1);
                assert_eq!(row["allocated_amount"], allocate * 100);
                assert_eq!(doc["cost_center"], "Main");
                assert_eq!(doc["total_allocated_amount"], f64::from(allocate * 100));
                assert_eq!(doc["base_total_allocated_amount"], f64::from(allocate * 100));
                assert_eq!(doc["unallocated_amount"], f64::from(115 - allocate * 100));
                assert_eq!(doc["difference_amount"], 5.0);
                assert!(state.frappe_form_dirty);
            }
        });
    }
    #[test]
    fn outstanding_autofill_syncs_exchange_deduction_after_allocation() {
        run_ui(|events| {
            for (received, existing, delta, default_account) in [
                (90, false, 10, "FX"), (110, true, -10, "FX"), (100, true, 0, "FX"), (90, false, 10, ""),
            ] {
                let server = DeskServer::new(|request| {
                    if request.route.ends_with(DIMENSIONS) {
                        return DeskReply::json(json!({"message": [[], {}]}));
                    }
                    let method = request.route.strip_prefix("POST /api/method/");
                    if !matches!(method, Some(OUTSTANDING | "run_doc_method" | "frappe.desk.search.search_link")) {
                        return DeskReply::json(json!({"message": {}}));
                    }
                    let body: Value = serde_json::from_str(&request.body).unwrap();
                    if request.route == "POST /api/method/frappe.desk.search.search_link" {
                        assert_eq!(body["doctype"], "Account");
                        assert_eq!(body["filters"], json!({"company": "Test"}));
                        return DeskReply::json(json!({"message": [{"value": "Manual FX"}]}));
                    }
                    let args: Value = serde_json::from_str(body["args"].as_str().unwrap()).unwrap();
                    if request.route == format!("POST /api/method/{OUTSTANDING}") {
                        assert_eq!(args["party_account"], "Debtors");
                        assert_eq!(args["get_outstanding_invoices"], true);
                        return DeskReply::json(json!({"message": [{
                            "voucher_type": "Sales Invoice", "voucher_no": "SI-1", "outstanding_amount": 100
                        }]}));
                    }
                    assert_eq!(request.route, "POST /api/method/run_doc_method");
                    assert_eq!(body["method"], "allocate_amount_to_references");
                    assert_eq!(args["paid_amount"], 100.0);
                    let mut doc: Value = serde_json::from_str(body["docs"].as_str().unwrap()).unwrap();
                    assert_eq!(doc["base_paid_amount"], 100.0);
                    doc["references"][0]["allocated_amount"] = json!(100);
                    DeskReply::json(json!({"docs": [doc]}))
                });
                let fixture = DeskFixture::signed_in(
                    &server.url,
                    Route::Form { doctype: "Payment Entry".into(), name: "PAY-1".into() },
                );
                let mut deductions = vec![json!({"name": "existing-fee", "idx": 1, "amount": 0})];
                if existing {
                    deductions.push(json!({"name": "existing-fx", "idx": 2, "account": "Chosen FX",
                        "cost_center": "Chosen CC", "is_exchange_gain_loss": 1, "amount": 30}));
                }
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Payment Entry".into()];
                    state.frappe_current_document = "PAY-1".into();
                    state.frappe_boot = Some(json!({"docs": [{
                        "doctype": ":Company", "name": "Test", "default_currency": "USD",
                        "exchange_gain_loss_account": default_account, "cost_center": "Main"
                    }]}));
                    state.frappe_current_document_payload = Some(json!({
                        "doctype": "Payment Entry", "name": "PAY-1", "docstatus": 0,
                        "posting_date": "2026-12-08", "company": "Test", "party_type": "Customer",
                        "payment_type": "Receive", "party": "P-1", "paid_from": "Debtors",
                        "paid_from_account_currency": "USD", "paid_to_account_currency": "EUR",
                        "source_exchange_rate": 1, "target_exchange_rate": 2, "paid_amount": 0,
                        "received_amount": received / 2, "base_paid_amount": 0, "base_received_amount": received,
                        "deductions": deductions, "references": []
                    }));
                }
                let app = &fixture.app;
                app.invoke_frappe_action_selected("get_outstanding_invoices".into());
                events.until("outstanding filters", || app.get_quick_entry_open());
                app.invoke_quick_entry_save_clicked();
                events.until("outstanding allocation finished", || !app.get_frappe_form_busy());
                if default_account.is_empty() {
                    assert_eq!(app.get_payment_outstanding_action(), ACCOUNT_PROMPT);
                    app.invoke_quick_entry_link_search_requested(EXCHANGE_ACCOUNT.into(), "Account".into());
                    events.until("company account search results", || {
                        fixture.desk.borrow().write.state.link_popup.options.len() == 1
                    });
                    app.invoke_link_popup_option_selected("Manual FX".into());
                    app.invoke_quick_entry_save_clicked();
                    assert!(!app.get_quick_entry_open());
                }

                let state = fixture.state.borrow();
                let doc = state.frappe_current_document_payload.as_ref().unwrap();
                assert_eq!(doc["base_received_amount"], received);
                assert_eq!(doc["references"][0]["allocated_amount"], 100);
                assert_eq!(doc["deductions"][0]["name"], "existing-fee");
                assert_eq!(doc["deductions"].as_array().unwrap().len(), if delta == 0 { 1 } else { 2 });
                if delta != 0 {
                    let deduction = &doc["deductions"][1];
                    assert_eq!(deduction["is_exchange_gain_loss"], 1);
                    assert_eq!(deduction["amount"], f64::from(delta));
                    let account = if existing { "Chosen FX" }
                        else if default_account.is_empty() { "Manual FX" }
                        else { default_account };
                    assert_eq!(deduction["account"], account);
                    assert_eq!(deduction["cost_center"], if existing { "Chosen CC" } else { "Main" });
                }
                assert_eq!(doc["difference_amount"], 0.0);
                let requests = server.requests.lock().unwrap();
                let flags = requests.iter().filter(|request| request.route.ends_with("/run_doc_method"))
                    .map(|request| {
                        let body: Value = serde_json::from_str(&request.body).unwrap();
                        let args: Value = serde_json::from_str(body["args"].as_str().unwrap()).unwrap();
                        args["paid_amount_change"].as_bool().unwrap()
                    }).collect::<Vec<_>>();
                assert_eq!(flags, [true, false]);
            }
        });
    }
}
