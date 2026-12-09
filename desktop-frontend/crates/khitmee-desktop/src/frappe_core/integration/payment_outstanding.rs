use super::*;
use crate::frappe_write::{child_table::add_child_row, state::QuickEntryState};
use khitmee_erp::write_path::extract_doctype_meta;
use serde_json::{json, Value};

const DIMENSIONS: &str = "erpnext.accounts.doctype.accounting_dimension.accounting_dimension.get_dimensions";
const OUTSTANDING: &str = "erpnext.accounts.doctype.payment_entry.payment_entry.get_outstanding_reference_documents";
const INVOICES: &str = "Get Outstanding Invoices";
const ORDERS: &str = "Get Outstanding Orders";
const ACCOUNT_PROMPT: &str = "Please Specify Account";
pub(super) const EXCHANGE_ACCOUNT: &str = "exchange_gain_loss_account";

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
    spawn_form_operation(
        app,
        desk,
        move || client.post_method(DIMENSIONS, &json!({"with_cost_center_and_project": "true"})),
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
            for dimension in dimensions[0].as_array().into_iter().flatten() {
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
        return submit_exchange_account(app, state, desk);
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
    let boot = state.frappe_boot.as_ref();
    let currency = crate::frappe_core::boot::frappe_company_currency(boot, &doc).map(str::to_owned);
    let round = BaseAmountRound {
        precision: state.sysdefaults.currency_precision.min(15),
        method: boot.and_then(|boot| boot["sysdefaults"]["rounding_method"].as_str()).unwrap_or_default().into(),
    };
    let child = state
        .frappe_metadata
        .get("Payment Entry")
        .and_then(|meta| extract_doctype_meta(meta, "Payment Entry Reference"));
    let invoices = action == INVOICES;
    spawn_form_operation(
        app,
        desk,
        move || {
            fetch(&client, &mut doc, filters, invoices, currency, round, child.as_ref())?;
            Ok::<_, String>(doc)
        },
        |app, state, _, result| match result {
            Ok(doc) => apply(app, state, doc),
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

fn submit_exchange_account(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers) {
    let dialog = &mut desk.write.state.quick_entry;
    let Some(account) = dialog.draft_doc[EXCHANGE_ACCOUNT].as_str().filter(|account| !account.is_empty()) else {
        dialog.error_message = "Exchange Gain Loss Account is required.".into();
        sync_write_dialogs_to_ui(app, desk);
        return;
    };
    let Some(mut doc) = state.frappe_current_document_payload.clone() else { return };
    let child = state.frappe_metadata.get("Payment Entry")
        .and_then(|meta| extract_doctype_meta(meta, "Payment Entry Deduction"));
    let company = state.frappe_boot.as_ref()
        .and_then(|boot| super::super::transaction_defaults::company_doc(boot, doc["company"].as_str()?))
        .unwrap_or(&Value::Null);
    let gain = exchange_gain(&doc, &payment_round(state, child.as_ref()));
    set_exchange_deduction(&mut doc, gain, Some(account), company, child.as_ref());
    let receive = doc["payment_type"] == "Receive";
    let pay = doc["payment_type"] == "Pay";
    update_totals(&mut doc, &payment_round(state, None), receive, pay);
    dialog.close();
    app.set_payment_outstanding_action("".into());
    desk.write.dismiss_link_popup();
    sync_write_dialogs_to_ui(app, desk);
    apply(app, state, doc);
}

fn fetch(
    client: &ErpClient,
    doc: &mut Value,
    filters: serde_json::Map<String, Value>,
    invoices: bool,
    currency: Option<String>,
    round: BaseAmountRound,
    child: Option<&Value>,
) -> Result<(), String> {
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
    update_totals(doc, &round, receive, pay);
    Ok(())
}

pub(super) fn edit_amount(
    app: &AppWindow, state: &PilotState, desk: &FullDeskControllers, key: &str, fieldtype: &str, value: &str,
) -> bool {
    if active_frappe_doctype(state) != "Payment Entry"
        || !matches!(key, "paid_amount" | "received_amount" | "source_exchange_rate" | "target_exchange_rate")
    {
        return false;
    }
    let (Some(client), Some(mut doc)) = (state.erp_client.clone(), state.frappe_current_document_payload.clone()) else {
        return false;
    };
    if app.get_frappe_form_busy() || !super::super::form::set_edited_field(&mut doc, key, fieldtype, value) {
        return true;
    }
    let key = key.to_owned();
    let company = state.frappe_boot.as_ref()
        .and_then(|boot| super::super::transaction_defaults::company_doc(boot, doc["company"].as_str()?))
        .cloned().unwrap_or(Value::Null);
    let allocate = desk.payment_allocate.get().map_or(json!(false), |flag| json!(flag));
    let child = state.frappe_metadata.get("Payment Entry")
        .and_then(|meta| extract_doctype_meta(meta, "Payment Entry Deduction"));
    let base_round = payment_round(state, None);
    let deduction_round = payment_round(state, child.as_ref());
    spawn_form_operation(app, desk, move || {
        let needs_account = refresh_payment_amount(&client, &mut doc, &key, &allocate, &company, &base_round,
            &deduction_round, child.as_ref())?;
        Ok::<_, String>((doc, needs_account))
    }, |app, state, desk, result| match result {
        Ok((doc, needs_account)) => {
            apply(app, state, doc);
            if needs_account {
                let mut account = field(EXCHANGE_ACCOUNT, "Exchange Gain Loss Account", "Link", "Account");
                account.required = true;
                desk.write.state.quick_entry = QuickEntryState {
                    open: true, doctype: "Payment Entry".into(), draft_doc: json!({}),
                    fields: vec![account], ..Default::default()
                };
                app.set_payment_outstanding_action(ACCOUNT_PROMPT.into());
                sync_write_dialogs_to_ui(app, desk);
            }
        }
        Err(error) => {
            repaint_frappe_form(app, state);
            show_frappe_form_error(app, "Update field", &error);
        }
    });
    true
}

fn payment_round(state: &PilotState, deduction: Option<&Value>) -> BaseAmountRound {
    let override_precision = deduction.into_iter().flat_map(frappe_fields)
        .find(|field| field["fieldname"] == "amount")
        .map(|field| number(&field["precision"]) as usize)
        .filter(|precision| *precision > 0);
    BaseAmountRound {
        precision: override_precision.unwrap_or(state.sysdefaults.currency_precision).min(15),
        method: state.frappe_boot.as_ref().and_then(|boot| boot["sysdefaults"]["rounding_method"].as_str())
            .unwrap_or_default().into(),
    }
}

fn refresh_payment_amount(
    client: &ErpClient, doc: &mut Value, key: &str, allocate: &Value, company: &Value,
    base_round: &BaseAmountRound, deduction_round: &BaseAmountRound, child: Option<&Value>,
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
        let other_rate = if rate_edit && number(&doc[other_rate]) != 0.0 {
            number(&doc[other_rate])
        } else {
            exchange_rate(doc, other_currency, other_rate, company["default_currency"].as_str())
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
    let gain = exchange_gain(doc, deduction_round);
    let account = company[EXCHANGE_ACCOUNT].as_str().filter(|account| !account.is_empty());
    let needs_account = !set_exchange_deduction(doc, gain, account, company, child);
    update_totals(doc, base_round, receive, pay);
    Ok(needs_account)
}

fn exchange_gain(doc: &Value, round: &BaseAmountRound) -> f64 {
    round.apply(number(&doc["base_paid_amount"]) - number(&doc["base_received_amount"]))
}

fn set_exchange_deduction(
    doc: &mut Value, gain: f64, account: Option<&str>, company: &Value, child: Option<&Value>,
) -> bool {
    let row = doc["deductions"].as_array().and_then(|rows|
        rows.iter().position(|row| frappe_boolish(row.get("is_exchange_gain_loss"))));
    match (gain, row, account) {
        (0.0, Some(index), _) => {
            crate::frappe_write::child_table::delete_child_row(doc, "deductions", index);
        }
        (0.0, None, _) => {}
        (_, Some(index), _) => doc["deductions"][index]["amount"] = json!(gain),
        (_, None, Some(account)) => {
            let index = add_child_row(doc, "deductions", "Payment Entry Deduction", child);
            let row = &mut doc["deductions"][index];
            row["account"] = json!(account);
            row["cost_center"] = company["cost_center"].clone();
            row["is_exchange_gain_loss"] = json!(1);
            row["amount"] = json!(gain);
        }
        (_, None, None) => return false,
    }
    true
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

fn update_totals(doc: &mut Value, round: &BaseAmountRound, receive: bool, pay: bool) {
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
        let server = DeskServer::new(|request| {
            assert_eq!(request.route, "POST /api/method/run_doc_method");
            let args: Value = serde_json::from_str(&request.body).unwrap();
            assert_eq!(args["method"], "allocate_amount_to_references");
            let doc: Value = serde_json::from_str(args["docs"].as_str().unwrap()).unwrap();
            assert_eq!(doc["base_paid_amount"], json!(120.0));
            assert_eq!(doc["base_received_amount"], json!(110));
            assert_eq!(serde_json::from_str::<Value>(args["args"].as_str().unwrap()).unwrap(),
                json!({"paid_amount": 120.0, "paid_amount_change": true, "allocate_payment_amount": false}));
            DeskReply::json(json!({"docs":[{"references":[{"allocated_amount":0}]}]}))
        });
        let client = ErpClient::from_session_sid(&server.url, "fixture").unwrap();
        let mut doc = json!({
            "doctype": "Payment Entry", "name": "PE-1", "payment_type": "Receive", "party": "Customer",
            "paid_amount": 120, "received_amount": 55, "source_exchange_rate": 1, "target_exchange_rate": 2,
            "base_paid_amount": 100, "base_received_amount": 110, "paid_from_account_currency": "MMK",
            "paid_to_account_currency": "USD", "references": [{"allocated_amount": 100}],
        });
        let company = json!({"default_currency":"MMK", "exchange_gain_loss_account":"Exchange", "cost_center":"Main"});
        let round = BaseAmountRound { precision: 2, method: String::new() };
        refresh_payment_amount(&client, &mut doc, "paid_amount", &json!(false), &company, &round, &round, None).unwrap();
        assert_eq!(doc["deductions"][0]["account"], "Exchange");
        assert_eq!(doc["deductions"][0]["cost_center"], "Main");
        assert_eq!(doc["deductions"][0]["amount"], json!(10.0));
        assert_eq!(doc["references"][0]["allocated_amount"], 0);
        doc["received_amount"] = json!(65);
        refresh_payment_amount(&client, &mut doc, "received_amount", &json!(false), &company, &round, &round, None).unwrap();
        assert_eq!(doc["deductions"].as_array().unwrap().len(), 1);
        assert_eq!(doc["deductions"][0]["amount"], json!(-10.0));
        doc["source_exchange_rate"] = json!(1.5);
        refresh_payment_amount(&client, &mut doc, "source_exchange_rate", &json!(false), &company, &round, &round, None).unwrap();
        assert_eq!(doc["received_amount"], json!(90.0));
        assert_eq!(doc["deductions"], json!([]));
        doc["payment_type"] = json!("Pay");
        doc["target_exchange_rate"] = json!(3);
        refresh_payment_amount(&client, &mut doc, "target_exchange_rate", &json!(false), &company, &round, &round, None).unwrap();
        assert_eq!(doc["paid_amount"], json!(180.0));
        assert_eq!(doc["deductions"], json!([]));
        assert_eq!(server.requests.lock().unwrap().len(), 1);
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
}
