use super::*;
use crate::frappe_core::list::{frappe_js_number as number, frappe_js_truthy as truthy};
use crate::frappe_core::transaction_totals::{round_js, RoundingMethod};
use serde_json::{json, Value};

pub(in crate::frappe_core) const LABEL: &str = "UnReconcile";
const HAS_REFERENCES: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.doc_has_references";
const LINKED: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.get_linked_payments_for_doc";
const CREATE: &str = "erpnext.accounts.doctype.unreconcile_payment.unreconcile_payment.create_unreconcile_doc_for_selection";

pub(in crate::frappe_core) fn eligible(doc: &Value) -> bool {
    doc["docstatus"] == 1 && match doc["doctype"].as_str() {
        Some("Sales Invoice" | "Purchase Invoice" | "Payment Entry") => true,
        Some("Journal Entry") => matches!(doc["voucher_type"].as_str(), Some("Journal Entry" | "Bank Entry" | "Cash Entry")),
        _ => false,
    }
}

pub(in crate::frappe_core) fn has_references(client: &ErpClient, doc: &Value) -> bool {
    eligible(doc) && client.post_method(HAS_REFERENCES, &json!({"doctype": doc["doctype"], "docname": doc["name"]}))
        .is_ok_and(|count| count.as_f64().is_some_and(|count| count != 0.0))
}

pub(super) fn open(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| eligible(doc)) else { return };
    if !app.get_frappe_form_grouped_actions().iter().any(|action| action == LABEL) { return; }
    let Some(client) = state.erp_client.clone() else { return };
    let args = json!({"company": doc["company"], "doctype": doc["doctype"], "docname": doc["name"]});
    spawn_form_operation(app, desk, move || client.post_method(LINKED, &args), |app, state, _, result| match result {
        Ok(Value::Array(rows)) => {
            let parent = state.frappe_current_document_payload.as_ref();
            app.set_unreconcile_rows(slint_model(rows.iter().map(|row| allocation_row(row, parent, state)).collect()));
            app.set_unreconcile_open(true);
        }
        Ok(_) => (),
        Err(error) => payment_reconciliation::message(app, &friendly_message(error.as_ref())),
    });
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

fn numeric_precision(value: &Value) -> Option<usize> {
    value.as_u64().map(|value| value as usize)
        .or_else(|| value.as_f64().map(|value| value.trunc() as usize))
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn number_format_precision(format: &str) -> usize {
    let separator = match format {
        "#.###" | "#,###" => return 0,
        "#.###,##" | "# ###,##" => ',',
        _ => '.',
    };
    format.split(separator).nth(1).map_or(0, str::len)
}

fn decimal_places(value: &Value) -> usize {
    match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }.split_once('.').map_or(0, |(_, decimals)| decimals.len())
}

fn fraction_units(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Number(number)) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => "100".to_owned(),
    }
}

fn grouped_digits(digits: &str, separator: &str, indian: bool) -> String {
    let len = digits.len();
    if len <= 3 { return digits.to_owned(); }
    if indian {
        let split = len - 3;
        let last = &digits[split..];
        let mut end = split;
        let mut groups = Vec::new();
        while end > 0 {
            let start = end.saturating_sub(2);
            groups.push(&digits[start..end]);
            end = start;
        }
        groups.reverse();
        let mut output = groups.join(separator);
        output.push_str(separator);
        output.push_str(last);
        output
    } else {
        let first = match len % 3 { 0 => 3, remainder => remainder };
        let mut output = digits[..first].to_owned();
        let mut index = first;
        while index < len {
            output.push_str(separator);
            output.push_str(&digits[index..index + 3]);
            index += 3;
        }
        output
    }
}

fn format_display_number(value: f64, precision: usize, number_format: &str) -> String {
    if !value.is_finite() { return value.to_string(); }
    let normalized = if value == 0.0 { 0.0 } else { value };
    let fixed = format!("{:.*}", precision, normalized);
    let negative = fixed.starts_with('-');
    let unsigned = fixed.strip_prefix('-').unwrap_or(&fixed);
    let (integer, fraction) = unsigned.split_once('.')
        .map(|(integer, fraction)| (integer, Some(fraction))).unwrap_or((unsigned, None));
    let (group_separator, decimal_separator, indian) = match number_format.trim() {
        "#.###,##" => (".", ",", false),
        "# ###.##" => (" ", ".", false),
        "# ###,##" => (" ", ",", false),
        "#'###.##" => ("'", ".", false),
        "#, ###.##" => (", ", ".", false),
        "#,##,###.##" => (",", ".", true),
        "#.###" => (".", "", false),
        "#,###" => (",", "", false),
        _ => (",", ".", false),
    };
    let mut output = String::new();
    if negative { output.push('-'); }
    output.push_str(&grouped_digits(integer, group_separator, indian));
    if let Some(fraction) = fraction.filter(|fraction| !fraction.is_empty() && !decimal_separator.is_empty()) {
        output.push_str(decimal_separator);
        output.push_str(fraction);
    }
    output
}

fn allocation_amount(row: &Value, parent: Option<&Value>, state: &PilotState) -> String {
    if row["allocated_amount"].is_null() { return String::new(); }
    let amount = crate::frappe_report::format::value_as_f64(&row["allocated_amount"]).unwrap_or_default();
    let boot = state.frappe_boot.as_ref();
    let sys = boot.and_then(|boot| boot.get("sysdefaults"));
    let user_defaults = boot.and_then(|boot| boot["user"].get("defaults")).or(sys);
    let default_value = |key: &str| user_defaults.and_then(|defaults| defaults.get(key))
        .or_else(|| sys.and_then(|defaults| defaults.get(key)));
    let fallback_currency = state.sysdefaults.default_currency.as_str();
    let default_currency = sys.and_then(|defaults| nonempty(&defaults["currency"]))
        .unwrap_or(if fallback_currency.is_empty() { "USD" } else { fallback_currency });
    let currency = nonempty(&row["account_currency"])
        .or_else(|| parent.and_then(|doc| nonempty(&doc["account_currency"])))
        .unwrap_or(default_currency);
    let currency_doc = boot.and_then(|boot| boot["docs"].as_array())
        .and_then(|docs| docs.iter().find(|doc| doc["doctype"] == ":Currency" && doc["name"] == currency));
    let currency_format = sys.and_then(|defaults| defaults.get("use_number_format_from_currency"))
        .is_some_and(|value| number(value) == 1.0)
        .then(|| currency_doc.and_then(|doc| nonempty(&doc["number_format"]))).flatten();
    let number_format = currency_format
        .or_else(|| sys.and_then(|defaults| nonempty(&defaults["number_format"])))
        .unwrap_or(&state.sysdefaults.number_format);
    let explicit_precision = if boot.is_some() {
        default_value("currency_precision").and_then(numeric_precision)
    } else {
        Some(state.sysdefaults.currency_precision)
    };
    let mut precision = explicit_precision.unwrap_or_else(|| number_format_precision(number_format));
    if precision > 2 {
        let decimals = decimal_places(&row["allocated_amount"]);
        if decimals < 3 || decimals < precision {
            let fraction = fraction_units(currency_doc.and_then(|doc| doc.get("fraction_units")));
            if decimals < fraction.len() { precision = fraction.len() - 1; }
        }
    }
    let rounding_method = match sys.and_then(|defaults| defaults["rounding_method"].as_str()) {
        Some("Banker's Rounding") => RoundingMethod::Bankers,
        Some("Commercial Rounding") => RoundingMethod::Commercial,
        _ => RoundingMethod::Legacy,
    };
    let rounded = round_js(amount, precision, rounding_method);
    let formatted = format_display_number(rounded, precision, number_format);
    if matches!(sys.and_then(|defaults| defaults["hide_currency_symbol"].as_str()), Some("1" | "Yes")) {
        return formatted;
    }
    let symbol = currency_doc.and_then(|doc| nonempty(&doc["symbol"])).unwrap_or(currency);
    if currency_doc.is_some_and(|doc| truthy(&doc["symbol_on_right"])) {
        format!("{formatted} {symbol}")
    } else {
        format!("{symbol} {formatted}")
    }
}

fn allocation_row(row: &Value, parent: Option<&Value>, state: &PilotState) -> crate::UnreconcileRow {
    let text = |key: &str| row[key].as_str().unwrap_or_default();
    let boot = state.frappe_boot.as_ref();
    crate::UnreconcileRow {
        company: text("company").into(),
        voucher_type: text("reference_doctype").into(),
        voucher_no: text("reference_name").into(),
        amount: allocation_amount(row, parent, state).into(),
        checked: false,
        voucher_type_link: frappe_boot_user_can(boot, "can_read", "DocType"),
        voucher_no_link: frappe_boot_user_can(boot, "can_read", text("reference_doctype")),
    }
}

fn selection(doc: &Value, row: crate::UnreconcileRow) -> Value {
    let current = (doc["doctype"].as_str().unwrap_or_default(), doc["name"].as_str().unwrap_or_default());
    let reference = (row.voucher_type.as_str(), row.voucher_no.as_str());
    let (voucher, against) = if matches!(current.0, "Sales Invoice" | "Purchase Invoice") {
        (reference, current)
    } else {
        (current, reference)
    };
    json!({"company": row.company.as_str(), "voucher_type": voucher.0, "voucher_no": voucher.1,
        "against_voucher_type": against.0, "against_voucher_no": against.1})
}

fn submit(app: &AppWindow, state: &PilotState, desk: &FullDeskControllers) {
    let Some(doc) = state.frappe_current_document_payload.as_ref().filter(|doc| eligible(doc)) else { return };
    let selections: Vec<_> = app.get_unreconcile_rows().iter().filter(|row| row.checked)
        .map(|row| selection(doc, row)).collect();
    if selections.is_empty() {
        return payment_reconciliation::message(app, "No Selection");
    }
    let Some(client) = state.erp_client.clone() else { return };
    let doctype = active_frappe_doctype(state).to_owned();
    let name = state.frappe_current_document.clone();
    if spawn_form_write(app, desk, move || {
        let response = client.post_method(CREATE, &json!({"selections": selections}))
            .map_err(|error| friendly_message(error.as_ref()))?;
        Ok(((doctype, name.clone()), (name, response)))
    }, |app, state, _, result| match result {
        Ok((name, response)) => {
            super::super::form::refresh_frappe_form(app, state, &name);
            let messages = response["_server_messages"].as_str()
                .and_then(|messages| serde_json::from_str::<Vec<String>>(messages).ok()).unwrap_or_default();
            let text = messages.iter().filter_map(|message| {
                let message = serde_json::from_str::<Value>(message).ok()?;
                Some(super::super::boot::frappe_html_description_text(message["message"].as_str()?))
            }).collect::<Vec<_>>().join("\n");
            if !text.is_empty() { payment_reconciliation::message(app, &text); }
        }
        Err(error) => payment_reconciliation::message(app, &error),
    }) {
        close(app);
    }
}

pub(super) fn close(app: &AppWindow) {
    app.set_unreconcile_rows(Default::default());
    app.set_unreconcile_all_checked(false);
    app.set_unreconcile_open(false);
}

fn open_allocation_link(app: &AppWindow, state: &mut PilotState, desk: &mut FullDeskControllers, index: i32, voucher_type: bool) {
    if index < 0 { return; }
    let Some(row) = app.get_unreconcile_rows().row_data(index as usize) else { return; };
    if !(if voucher_type { row.voucher_type_link } else { row.voucher_no_link }) { return; }
    let (doctype, name) = if voucher_type {
        ("DocType".to_owned(), row.voucher_type.to_string())
    } else {
        (row.voucher_type.to_string(), row.voucher_no.to_string())
    };
    if doctype.is_empty() || name.is_empty() { return; }
    navigate_and_load(app, state, desk, Route::Form { doctype, name });
}

pub(super) fn bind(app: &AppWindow) {
    let weak = app.as_weak();
    app.on_unreconcile_event(move |action, index| {
        let Some(app) = weak.upgrade().filter(|app| app.get_unreconcile_open()) else { return };
        with_desk_state(|state, desk| match action.as_str() {
            "close" => close(&app),
            "submit" => submit(&app, state, desk),
            "open-type" => open_allocation_link(&app, state, desk, index, true),
            "open-voucher" => open_allocation_link(&app, state, desk, index, false),
            "toggle" => {
                let rows = app.get_unreconcile_rows();
                if index == -1 {
                    let checked = !app.get_unreconcile_all_checked();
                    for (index, mut row) in rows.iter().enumerate() {
                        row.checked = checked;
                        rows.set_row_data(index, row);
                    }
                } else if let Some(mut row) = rows.row_data(index as usize) {
                    row.checked = !row.checked;
                    rows.set_row_data(index as usize, row);
                }
                app.set_unreconcile_all_checked(rows.iter().all(|row| row.checked));
            }
            _ => (),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::desktop_test_support::{DeskFixture, DeskReply, DeskServer, run_ui};
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

    #[test]
    fn unreconcile_amount_formatting_covers_frappe_number_styles() {
        assert_eq!(format_display_number(1_234_567.5, 2, "#,###.##"), "1,234,567.50");
        assert_eq!(format_display_number(1_234_567.5, 2, "#.###,##"), "1.234.567,50");
        assert_eq!(format_display_number(1_234_567.5, 2, "# ###.##"), "1 234 567.50");
        assert_eq!(format_display_number(1_234_567.5, 2, "# ###,##"), "1 234 567,50");
        assert_eq!(format_display_number(1_234_567.5, 2, "#'###.##"), "1'234'567.50");
        assert_eq!(format_display_number(1_234_567.5, 2, "#, ###.##"), "1, 234, 567.50");
        assert_eq!(format_display_number(12_345_678.0, 0, "#,##,###.##"), "1,23,45,678");
        assert_eq!(format_display_number(1_234.6, 0, "#,###"), "1,235");
        assert_eq!(format_display_number(1_234.56, 2, "#,###"), "1,234");
    }

    #[test]
    fn desktop_accounting_parity_unreconcile_checks_references_and_submits_only_selected_allocations() {
        run_ui(|events| {
            for (doctype, reference, voucher, against) in [
                ("Sales Invoice", "Payment Entry", "Payment Entry", "Sales Invoice"),
                ("Payment Entry", "Sales Order", "Payment Entry", "Sales Order"),
                ("Journal Entry", "Purchase Order", "Journal Entry", "Purchase Order"),
            ] {
                let unlinked = Arc::new(AtomicBool::new(false));
                let written = Arc::clone(&unlinked);
                let server = DeskServer::new(move |request| {
                    let method = request.route.strip_prefix("POST /api/method/").unwrap_or_default();
                    let unlinked = written.load(Ordering::Relaxed);
                    if request.route.starts_with("GET /api/resource/") && request.route.ends_with("/DOC-1") {
                        return DeskReply::json(json!({"data": {"name": "DOC-1", "doctype": doctype,
                            "docstatus": 1, "company": "Example", "voucher_type": "Bank Entry",
                            "outstanding_amount": if unlinked { 85 } else { 0 }}}));
                    }
                    match method {
                        HAS_REFERENCES => DeskReply::json(json!({"message": if unlinked { 0 } else { 2 }})),
                        LINKED => DeskReply::json(json!({"message": [
                            {"company": "Example", "reference_doctype": reference, "reference_name": "REF-1", "allocated_amount": 1234.5, "account_currency": "USD"},
                            {"company": "Example", "reference_doctype": reference, "reference_name": "REF-2", "allocated_amount": 15, "currency": "EUR"}
                        ]})),
                        CREATE => {
                            written.store(true, Ordering::Relaxed);
                            let notices = json!([json!({"message":"Payment allocation unlinked"}).to_string()]);
                            DeskReply::json(json!({"_server_messages": notices.to_string()}))
                        }
                        _ => DeskReply::json(json!({"message": {}})),
                    }
                });
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: doctype.into(), name: "DOC-1".into() });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec![doctype.into()];
                    state.frappe_metadata.insert(doctype.into(), json!({"docs": [{"doctype":"DocType", "name":doctype, "fields":[]}]}));
                    state.frappe_boot = Some(json!({
                        "user": {"can_read": [doctype, reference, "DocType"],
                            "defaults": {"use_number_format_from_currency":"0", "currency_precision":""}},
                        "sysdefaults": {"currency":"MMK", "number_format":"#,###.##",
                            "use_number_format_from_currency":"1", "currency_precision":""},
                        "docs": [
                            {"doctype":":Currency", "name":"USD", "symbol":"$", "symbol_on_right":0,
                                "number_format":"#.###,##", "fraction_units":100},
                            {"doctype":":Currency", "name":"MMK", "symbol":"MMK", "symbol_on_right":0,
                                "number_format":"#,###.##", "fraction_units":100}
                        ]
                    }));
                    for (kind, status, subtype) in [("Sales Order", 1, ""), (doctype, 0, ""), ("Journal Entry", 1, "Credit Note")] {
                        let doc = json!({"doctype": kind, "name":"DOC-1", "docstatus": status, "voucher_type": subtype});
                        assert!(!has_references(state.erp_client.as_ref().unwrap(), &doc));
                    }
                    super::super::super::form::refresh_frappe_form(app, &mut state, "DOC-1");
                }
                let visible = || app.get_frappe_form_grouped_actions().iter().any(|action| action == LABEL);
                events.until(LABEL, visible);
                app.invoke_frappe_action_selected(LABEL.into());
                events.until("allocation dialog", || app.get_unreconcile_open());
                let first = app.get_unreconcile_rows().row_data(0).unwrap();
                assert_eq!((first.company.as_str(), first.voucher_type.as_str(), first.voucher_no.as_str()), ("Example", reference, "REF-1"));
                assert_eq!(first.amount, "$ 1.234,50");
                assert_eq!(app.get_unreconcile_rows().row_data(1).unwrap().amount, "MMK 15.00");
                assert!(first.voucher_type_link && first.voucher_no_link);
                app.invoke_unreconcile_event("submit".into(), -1);
                assert_eq!(app.get_frappe_message_text(), "No Selection");
                assert!(app.get_unreconcile_open());
                assert!(!unlinked.load(Ordering::Relaxed));
                app.set_frappe_message_open(false);
                app.invoke_unreconcile_event("toggle".into(), -1);
                assert!(app.get_unreconcile_rows().iter().all(|row| row.checked));
                app.invoke_unreconcile_event("toggle".into(), 1);
                app.invoke_unreconcile_event("submit".into(), -1);
                events.until("unlinked voucher", || fixture.state.borrow().frappe_current_document_payload
                    .as_ref().is_some_and(|doc| doc["outstanding_amount"] == 85) && !visible());
                assert!(!app.get_unreconcile_open());
                assert_eq!(app.get_frappe_message_text(), "Payment allocation unlinked");
                let requests = server.requests.lock().unwrap();
                let calls: Vec<_> = requests.iter().filter_map(|request| {
                    let method = request.route.strip_prefix("POST /api/method/")?;
                    [HAS_REFERENCES, LINKED, CREATE].contains(&method)
                        .then(|| (method, serde_json::from_str::<Value>(&request.body).unwrap()))
                }).collect();
                let (voucher_no, against_no) = if doctype == "Sales Invoice" { ("REF-1", "DOC-1") } else { ("DOC-1", "REF-1") };
                assert_eq!(&calls[..3], &[
                    (HAS_REFERENCES, json!({"doctype": doctype, "docname": "DOC-1"})),
                    (LINKED, json!({"company": "Example", "doctype": doctype, "docname": "DOC-1"})),
                    (CREATE, json!({"selections": [{"company":"Example", "voucher_type":voucher, "voucher_no":voucher_no,
                        "against_voucher_type":against, "against_voucher_no":against_no}]})),
                ]);
            }
        });
    }

    #[test]
    fn desktop_accounting_parity_unreconcile_allocation_links_open_target_forms() {
        run_ui(|events| {
            let server = DeskServer::new(|request| {
                if request.route.starts_with("GET /api/resource/") && request.route.ends_with("/DOC-1") {
                    return DeskReply::json(json!({"data": {"name":"DOC-1", "doctype":"Sales Invoice",
                        "docstatus":1, "company":"Example", "outstanding_amount":0}}));
                }
                if request.route.starts_with("GET /api/resource/") && request.route.ends_with("/REF-1") {
                    return DeskReply::json(json!({"data": {"name":"REF-1", "doctype":"Payment Entry",
                        "docstatus":1, "company":"Example"}}));
                }
                let method = request.route.strip_prefix("POST /api/method/").unwrap_or_default();
                match method {
                    HAS_REFERENCES => DeskReply::json(json!({"message": 1})),
                    LINKED => DeskReply::json(json!({"message": [
                        {"company":"Example", "reference_doctype":"Payment Entry", "reference_name":"REF-1",
                            "allocated_amount":10, "account_currency":"USD"}
                    ]})),
                    _ => DeskReply::json(json!({"message": {}})),
                }
            });
            for (action, target_doctype, target_name) in [
                ("open-voucher", "Payment Entry", "REF-1"),
                ("open-type", "DocType", "Payment Entry"),
            ] {
                let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: "Sales Invoice".into(), name: "DOC-1".into() });
                let app = &fixture.app;
                {
                    let mut state = fixture.state.borrow_mut();
                    state.frappe_doctypes = vec!["Sales Invoice".into(), "Payment Entry".into(), "DocType".into()];
                    for doctype in ["Sales Invoice", "Payment Entry", "DocType"] {
                        state.frappe_metadata.insert(doctype.into(), json!({"docs": [{"doctype":"DocType", "name":doctype, "fields":[]}]}));
                    }
                    state.frappe_boot = Some(json!({
                        "user": {"can_read": ["Sales Invoice", "Payment Entry", "DocType"]},
                        "sysdefaults": {"currency":"USD", "number_format":"#,###.##"},
                        "docs": []
                    }));
                    super::super::super::form::refresh_frappe_form(app, &mut state, "DOC-1");
                }
                events.until(LABEL, || app.get_frappe_form_grouped_actions().iter().any(|action| action == LABEL));
                app.invoke_frappe_action_selected(LABEL.into());
                events.until("allocation dialog", || app.get_unreconcile_open());
                app.invoke_unreconcile_event(action.into(), 0);
                assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { doctype, name }
                    if doctype == target_doctype && name == target_name));
            }
        });
    }
}
