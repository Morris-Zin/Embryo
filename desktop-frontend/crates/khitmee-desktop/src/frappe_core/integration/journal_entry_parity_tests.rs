use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
use crate::frappe_core::{form::{refresh_frappe_form, save_frappe_form}, Route};
use serde_json::{json, Value};
use slint::Model;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

const ENTRY: &str = "Journal Entry";
const REVALUATION: &str = "Exchange Rate Revaluation";
const RATE: &str = "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_exchange_rate";
const ACCOUNT: &str = "POST /api/method/erpnext.accounts.doctype.journal_entry.journal_entry.get_account_details_and_party_type";
const FETCH: &str = "POST /api/method/frappe.client.validate_link_and_fetch";
const DOC_METHOD: &str = "POST /api/method/run_doc_method";

fn form_args(body: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://localhost/?{body}")).unwrap().query_pairs().into_owned().collect()
}

fn fixture(server: &DeskServer, doctype: &str, name: &str, docs: Value, doc: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(&server.url, if name.is_empty() {
        Route::NewForm { doctype: doctype.into() }
    } else { Route::Form { doctype: doctype.into(), name: name.into() } });
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec![doctype.into()];
        state.frappe_metadata.insert(doctype.into(), json!({"docs":docs}));
        state.frappe_current_document = name.into();
        state.frappe_current_document_payload = Some(doc);
        state.frappe_boot = Some(json!({"user":{"can_read":[doctype],"can_write":[doctype]},
            "sysdefaults":{"currency_precision":2,"link_field_results_limit":15,"currency":"USD"},
            "docs":[{"doctype":":Company","name":"Co","default_currency":"MMK"},
                {"doctype":":Currency","name":"USD","symbol":"$"}]}));
    }
    fixture
}

#[test]
fn reopening_and_reloading_foreign_currency_drafts_refreshes_bank_and_converts_rows() {
    run_ui(|events| {
        let saved = json!({"doctype":ENTRY,"name":"JV-1","docstatus":0,"company":"Co","multi_currency":1,
            "posting_date":"2026-12-09","accounts":[
                {"account":"Bank USD","account_currency":"USD","account_type":"Bank","exchange_rate":2,
                    "credit_in_account_currency":25,"credit":50,"reference_type":"Sales Invoice","reference_name":"SI-1"},
                {"account":"Cash USD","account_currency":"USD","exchange_rate":3,"debit_in_account_currency":10},
                {"account":"Cash MMK","account_currency":"MMK","exchange_rate":1,"debit_in_account_currency":70}
            ]});
        let server = DeskServer::new(move |request| match request.route.as_str() {
            RATE => DeskReply::json(json!({"message":4})),
            route if route.starts_with("GET /api/resource/Journal%20Entry/") => DeskReply::json(json!({"data":saved})),
            _ => DeskReply::json(json!({"message":{}})),
        });
        let fixture = fixture(&server, ENTRY, "JV-1", json!([{"doctype":"DocType","name":ENTRY,"fields":[]}]), Value::Null);
        let app = &fixture.app;
        refresh_frappe_form(app, &mut fixture.state.borrow_mut(), "JV-1");
        for expected_calls in [1, 2] {
            if expected_calls == 2 { app.invoke_frappe_action_selected("Reload".into()); }
            events.until("converted draft", || {
                let state = fixture.state.borrow();
                state.frappe_form_dirty && state.frappe_current_document_payload.as_ref().unwrap()["total_credit"].as_f64() == Some(100.0)
                    && server.requests.lock().unwrap().iter().filter(|request| request.route == RATE).count() == expected_calls
            });
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["total_debit"].as_f64(), Some(100.0));
            assert_eq!(doc["difference"].as_f64(), Some(0.0));
            assert_eq!(doc["accounts"][0]["exchange_rate"], 4);
            assert_eq!(doc["accounts"][1]["exchange_rate"], 3);
        }
        for request in server.requests.lock().unwrap().iter().filter(|request| request.route == RATE) {
            assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({
                "posting_date":"2026-12-09","account":"Bank USD","account_currency":"USD","company":"Co",
                "reference_type":"Sales Invoice","reference_name":"SI-1","debit":0.0,"credit":25.0,"exchange_rate":2}));
        }
    });
}

#[test]
fn selecting_bank_account_fetches_and_triggers_the_gl_account() {
    run_ui(|events| {
        let server = DeskServer::new(|request| DeskReply::json(json!({"message":match request.route.as_str() {
            FETCH => json!({"name":"BA-1","account":"Cash at Bank"}),
            ACCOUNT => json!({"account_type":"Bank","account_currency":"USD","exchange_rate":2,"bank_account":"BA-1"}),
            _ => json!({}),
        }})));
        let fixture = fixture(&server, ENTRY, "JV-1", json!([
            {"doctype":"DocType","name":ENTRY,"fields":[{"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}]},
            {"doctype":"DocType","name":"Journal Entry Account","fields":[{"fieldname":"bank_account","fieldtype":"Link","options":"Bank Account","ignore_user_permissions":0}]}
        ]), json!({"doctype":ENTRY,"name":"JV-1","docstatus":0,"company":"Co","posting_date":"2026-12-09","multi_currency":1,
            "accounts":[{"doctype":"Journal Entry Account","name":"row","debit_in_account_currency":30,"exchange_rate":1}]}));
        let app = &fixture.app;
        app.set_frappe_show_primary_action(true);
        app.invoke_frappe_grid_edit("accounts".into(), 0, "bank_account".into(), "BA-1".into());
        events.until("bank account fetched and projected", || fixture.state.borrow().desk_loads.form_enriched);
        let document = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        let row = &document["accounts"][0];
        assert_eq!(row["account"], "Cash at Bank");
        assert_eq!(row["bank_account"], "BA-1");
        assert_eq!(row["debit"].as_f64(), Some(60.0));
        app.invoke_frappe_grid_edit("accounts".into(), 0, "bank_account".into(), "BA-1".into());
        events.until("bank account reselected", || !app.get_frappe_form_busy());
        let requests = server.requests.lock().unwrap();
        let requests: Vec<_> = requests.iter().filter(|request| matches!(request.route.as_str(), FETCH | ACCOUNT | RATE)).collect();
        assert_eq!(requests.iter().map(|request| request.route.as_str()).collect::<Vec<_>>(), [FETCH, ACCOUNT, FETCH, ACCOUNT]);
        assert_eq!(form_args(&requests[0].body), HashMap::from([
            ("txt".into(),"BA-1".into()), ("docname".into(),"BA-1".into()), ("doctype".into(),"Bank Account".into()),
            ("reference_doctype".into(),"Journal Entry Account".into()), ("fields_to_fetch".into(),"[\"account\"]".into()),
            ("page_length".into(),"15".into()), ("link_fieldname".into(),"bank_account".into()), ("ignore_user_permissions".into(),"0".into()),
        ]));
        assert_eq!(serde_json::from_str::<Value>(&requests[1].body).unwrap(), json!({
            "account":"Cash at Bank","date":"2026-12-09","company":"Co","debit":30.0,"credit":0.0,"exchange_rate":1}));
    });
}

#[test]
fn new_companyless_draft_uses_first_series_and_boot_currency_without_rpc() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
        let fixture = fixture(&server, ENTRY, "", json!([{"doctype":"DocType","name":ENTRY,"fields":[
            {"fieldname":"naming_series","fieldtype":"Select","options":"JV-.YYYY.-\nALT-"},
            {"fieldname":"total_debit","fieldtype":"Currency","options":"Company:company:default_currency","default":"12"}
        ]}]), json!({"doctype":ENTRY,"docstatus":0}));
        let app = &fixture.app;
        refresh_frappe_form(app, &mut fixture.state.borrow_mut(), "");
        events.until("new Journal Entry", || fixture.state.borrow().desk_loads.form_enriched);
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert!(doc["company"].is_null());
        assert_eq!(doc["naming_series"], "JV-.YYYY.-");
        assert_eq!(app.get_frappe_form_fields().iter().find(|field| field.key == "total_debit").unwrap().value, "$ 12.00");
        assert!(server.requests.lock().unwrap().iter().all(|request| !request.route.contains("Currency") && !request.route.contains("Company")));
    });
}

#[test]
fn revaluation_journal_actions_run_on_the_source_and_link_to_created_drafts() {
    run_ui(|events| {
        let doc = json!({"doctype":REVALUATION,"name":"ERR-1","docstatus":1,"company":"Co","total_gain_loss":32});
        let returned = doc.clone();
        let checks = AtomicUsize::new(0);
        let server = DeskServer::new(move |request| {
            if request.route.starts_with("GET /api/resource/Exchange%20Rate%20Revaluation/") {
                return DeskReply::json(json!({"data":returned}));
            }
            DeskReply::json(if request.route == DOC_METHOD {
                match form_args(&request.body)["method"].as_str() {
                    "check_journal_and_reversal" => json!({"message":{"journals_posted":checks.fetch_add(1, Ordering::Relaxed) > 0,"reversals_posted":false}}),
                    "make_jv_entries" => json!({"message":{"revaluation_jv":"JV-1","zero_balance_jv":null}}),
                    "make_reverse_journal" => json!({"_server_messages":json!([json!({"message":
                        "A draft reverse journal for <b>JV-1</b> has been created: <a href=\"http://localhost/desk/journal-entry/JV-2\">JV-2</a>"}).to_string()]).to_string()}),
                    _ => json!({}),
                }
            } else { json!({"message":{}}) })
        });
        let fixture = fixture(&server, REVALUATION, "ERR-1", json!([{"doctype":"DocType","name":REVALUATION,"fields":[]}]), Value::Null);
        let app = &fixture.app;
        refresh_frappe_form(app, &mut fixture.state.borrow_mut(), "ERR-1");
        for (label, name) in [("Journal Entries", "JV-1"), ("Reversal Journal Entries", "JV-2")] {
            events.until(label, || app.get_frappe_form_create_actions().iter().any(|action| action == label));
            app.invoke_frappe_action_selected(label.into());
            events.until("created journal link", || app.get_frappe_message_open());
            assert_eq!(app.get_created_order_names().row_data(0).unwrap(), name);
            assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref(), Some(&doc));
            assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { name, .. } if name == "ERR-1"));
            if name == "JV-1" {
                assert_eq!(app.get_frappe_message_text(), "Journal entries have been created");
                app.set_frappe_message_open(false);
                app.invoke_frappe_action_selected("Reload".into());
            }
        }
        app.invoke_created_order_picked("JV-2".into());
        assert!(matches!(fixture.desk.borrow().router.current(), Route::Form { doctype, name } if doctype == ENTRY && name == "JV-2"));
        let requests = server.requests.lock().unwrap();
        let calls: Vec<_> = requests.iter().filter(|request| request.route == DOC_METHOD).map(|request| form_args(&request.body)).collect();
        assert_eq!(calls.iter().map(|args| args["method"].as_str()).collect::<Vec<_>>(),
            ["check_journal_and_reversal", "make_jv_entries", "check_journal_and_reversal", "make_reverse_journal"]);
        assert!(calls.iter().all(|args| args.len() == 2 && serde_json::from_str::<Value>(&args["docs"]).unwrap() == doc));
    });
}

#[test]
fn payment_entry_reference_rows_block_save_and_submit_with_the_web_message() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
        let doc = json!({"doctype":ENTRY,"name":"JV-1","docstatus":0,"company":"Co","posting_date":"2026-12-09",
            "accounts":[
                {"doctype":"Journal Entry Account","idx":1,"account":"Cash","reference_type":"Payment Entry","reference_name":"PE-1"},
                {"doctype":"Journal Entry Account","idx":2,"account":"Receivables","reference_type":"Sales Invoice","reference_name":"SI-1"},
                {"doctype":"Journal Entry Account","idx":3,"account":"Bank","reference_type":"Payment Entry","reference_name":"PE-2"}
            ]});
        let fixture = fixture(&server, ENTRY, "JV-1", json!([
            {"doctype":"DocType","name":ENTRY,"fields":[{"fieldname":"accounts","fieldtype":"Table","options":"Journal Entry Account"}]},
            {"doctype":"DocType","name":"Journal Entry Account","istable":1,"fields":[{"fieldname":"reference_type","fieldtype":"Link"}]}
        ]), doc);
        let app = &fixture.app;
        fixture.state.borrow_mut().frappe_form_dirty = true;
        let expected = "Rows: #1 and #3 have 'Payment Entry' as reference_type. This should not be set manually.";

        for action in ["Save", "Submit"] {
            app.set_frappe_primary_action_text(action.into());
            app.set_frappe_message_open(false);
            save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());
            assert!(app.get_frappe_message_open());
            assert_eq!(app.get_frappe_message_text(), expected);
            assert!(!fixture.desk.borrow().write.state.confirm_dialog.open);
        }
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != "POST /api/method/frappe.desk.form.save.savedocs"));
    });
}

#[test]
fn payment_entry_reference_message_formats_rows_and_respects_web_exceptions() {
    let doc = json!({"doctype":ENTRY,"docstatus":0,"accounts":[
        {"idx":1,"reference_type":"Payment Entry"},
        {"idx":2,"reference_type":"Payment Entry"},
        {"idx":3,"reference_type":"Payment Entry"}
    ]});
    assert_eq!(super::payment_reference_error(&doc).as_deref(),
        Some("Rows: #1, #2 and #3 have 'Payment Entry' as reference_type. This should not be set manually."));
    let mut generated = doc.clone();
    generated["is_system_generated"] = json!(1);
    assert_eq!(super::payment_reference_error(&generated), None);
    let mut submitted = doc;
    submitted["docstatus"] = json!(1);
    assert_eq!(super::payment_reference_error(&submitted), None);
}
