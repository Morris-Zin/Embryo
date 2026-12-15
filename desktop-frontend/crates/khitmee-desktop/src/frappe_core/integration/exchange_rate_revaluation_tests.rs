use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
use crate::frappe_core::{form::save_frappe_form, Route};
use serde_json::{json, Value};
use std::collections::HashMap;

const DOCTYPE_NAME: &str = "Exchange Rate Revaluation";
const CHILD: &str = "Exchange Rate Revaluation Account";
const DOC_METHOD: &str = "POST /api/method/run_doc_method";
const ACCOUNT_DETAILS: &str = "POST /api/method/erpnext.accounts.doctype.exchange_rate_revaluation.exchange_rate_revaluation.get_account_details";
const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";

fn form_args(body: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://localhost/?{body}")).unwrap().query_pairs().into_owned().collect()
}

fn metadata() -> Value {
    json!([
        {"doctype":"DocType","name":DOCTYPE_NAME,"fields":[
            {"fieldname":"company","fieldtype":"Link","options":"Company","reqd":1},
            {"fieldname":"posting_date","fieldtype":"Date","reqd":1},
            {"fieldname":"get_entries","fieldtype":"Button","label":"Get Entries"},
            {"fieldname":"accounts","fieldtype":"Table","options":CHILD,"reqd":1},
            {"fieldname":"rounding_loss_allowance","fieldtype":"Float","default":"0.05","precision":"9"},
            {"fieldname":"total_gain_loss","fieldtype":"Currency","read_only":1},
            {"fieldname":"gain_loss_unbooked","fieldtype":"Currency","read_only":1},
            {"fieldname":"gain_loss_booked","fieldtype":"Currency","read_only":1}
        ]},
        {"doctype":"DocType","name":CHILD,"istable":1,"fields":[
            {"fieldname":"account","fieldtype":"Link","options":"Account"},
            {"fieldname":"party_type","fieldtype":"Link","options":"DocType"},
            {"fieldname":"party","fieldtype":"Dynamic Link","options":"party_type"},
            {"fieldname":"account_currency","fieldtype":"Link","options":"Currency","read_only":1},
            {"fieldname":"balance_in_account_currency","fieldtype":"Currency","options":"account_currency","read_only":1},
            {"fieldname":"balance_in_base_currency","fieldtype":"Currency","read_only":1},
            {"fieldname":"current_exchange_rate","fieldtype":"Float","read_only":1,"precision":"9"},
            {"fieldname":"new_exchange_rate","fieldtype":"Float","reqd":1,"precision":"9"},
            {"fieldname":"new_balance_in_base_currency","fieldtype":"Currency"},
            {"fieldname":"gain_loss","fieldtype":"Currency"},
            {"fieldname":"zero_balance","fieldtype":"Check","read_only":1}
        ]}
    ])
}

fn row(account: &str) -> Value {
    json!({"doctype":CHILD,"name":"row-1","idx":1,"account":account,"party_type":"Customer","party":"Buyer",
        "account_currency":"USD","balance_in_account_currency":100,"balance_in_base_currency":200,
        "current_exchange_rate":2,"new_exchange_rate":2,"new_balance_in_base_currency":200,"gain_loss":0,"zero_balance":0})
}

fn draft() -> Value {
    json!({"doctype":DOCTYPE_NAME,"name":"ERR-1","docstatus":0,"company":"Co","posting_date":"2026-12-09",
        "rounding_loss_allowance":0.05,"accounts":[row("Bank - Co")],"total_gain_loss":0})
}

fn fixture(server: &DeskServer, doc: Value) -> DeskFixture {
    let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: DOCTYPE_NAME.into(), name: "ERR-1".into() });
    {
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes = vec![DOCTYPE_NAME.into()];
        state.frappe_active_doctype = 0;
        state.frappe_metadata.insert(DOCTYPE_NAME.into(), json!({"docs":metadata()}));
        state.frappe_current_document = "ERR-1".into();
        state.frappe_current_document_payload = Some(doc);
        state.frappe_boot = Some(json!({"user":{"can_read":[DOCTYPE_NAME],"can_write":[DOCTYPE_NAME]},
            "sysdefaults":{"currency_precision":2,"link_field_results_limit":15,"currency":"MMK"},
            "docs":[{"doctype":":Company","name":"Co","default_currency":"MMK"}]}));
        state.desk_loads.form_extras = Some(Default::default());
    }
    crate::frappe_core::form::render_frappe_form(&fixture.app, &mut fixture.state.borrow_mut(), true);
    fixture
}

#[test]
fn get_entries_replaces_rows_marks_dirty_and_recomputes_client_total() {
    run_ui(|events| {
        let original = draft();
        let request_doc = original.clone();
        let server = DeskServer::new(move |request| {
            if request.route == DOC_METHOD {
                return DeskReply::json(json!({"message":[
                    {"account":"Debtors - Co","party_type":"Customer","party":"Buyer","account_currency":"USD",
                        "balance_in_account_currency":100,"balance_in_base_currency":200,"current_exchange_rate":2,
                        "new_exchange_rate":2.1,"new_balance_in_base_currency":210,"gain_loss":10,"zero_balance":0},
                    {"account":"Rounding - Co","account_currency":"USD","balance_in_account_currency":0.01,
                        "balance_in_base_currency":0.02,"current_exchange_rate":2,"new_exchange_rate":0,
                        "new_balance_in_base_currency":0,"gain_loss":-0.02,"zero_balance":1}
                ]}));
            }
            DeskReply::json(json!({"message":{}}))
        });
        let fixture = fixture(&server, original);
        let app = &fixture.app;

        app.invoke_frappe_action_selected("get_entries".into());
        events.until("entries fetched", || {
            fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["accounts"].as_array().is_some_and(|rows| rows.len() == 2))
        });

        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(doc["accounts"][0]["doctype"], CHILD);
        assert_eq!(doc["accounts"][0]["parenttype"], DOCTYPE_NAME);
        assert_eq!(doc["accounts"][0]["parent"], "ERR-1");
        assert_eq!(doc["accounts"][0]["idx"], 1);
        assert_eq!(doc["accounts"][1]["idx"], 2);
        assert_eq!(doc["accounts"][0]["account"], "Debtors - Co");
        assert_eq!(doc["total_gain_loss"].as_f64(), Some(9.98));
        assert!(doc["gain_loss_booked"].is_null());
        assert!(doc["gain_loss_unbooked"].is_null());
        assert!(state.frappe_form_dirty);
        assert!(app.get_frappe_form_dirty());
        assert_eq!(app.get_frappe_primary_action_text(), "Save");

        let calls: Vec<_> = server.requests.lock().unwrap().iter()
            .filter(|request| request.route == DOC_METHOD)
            .map(|request| form_args(&request.body))
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["method"], "get_accounts_data");
        assert_eq!(serde_json::from_str::<Value>(&calls[0]["docs"]).unwrap(), request_doc);
        assert_eq!(calls[0].len(), 2);
    });
}

#[test]
fn account_and_party_edits_fetch_details_and_merge_without_erasing_existing_values() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route == ACCOUNT_DETAILS {
                return DeskReply::json(json!({"message":{"account_currency":"USD","balance_in_account_currency":125,
                    "balance_in_base_currency":250,"current_exchange_rate":2,"zero_balance":0}}));
            }
            DeskReply::json(json!({"message":{}}))
        });
        let fixture = fixture(&server, draft());
        let app = &fixture.app;

        app.invoke_frappe_grid_edit("accounts".into(), 0, "account".into(), "Receivable - Co".into());
        events.until("account details", || {
            fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["accounts"][0]["balance_in_base_currency"] == 250)
        });

        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        let row = &doc["accounts"][0];
        assert_eq!(row["account"], "Receivable - Co");
        assert_eq!(row["party"], "Buyer");
        assert_eq!(row["new_exchange_rate"], 2);
        assert_eq!(row["new_balance_in_base_currency"], 200);
        assert_eq!(row["gain_loss"].as_f64(), Some(0.0));
        assert_eq!(row["account_currency"], "USD");
        assert_eq!(doc["total_gain_loss"].as_f64(), Some(0.0));

        app.invoke_frappe_grid_open("accounts".into(), 0);
        app.invoke_child_modal_field_committed("party".into(), "Other Buyer".into());
        events.until("modal party details", || {
            server.requests.lock().unwrap().iter().filter(|request| request.route == ACCOUNT_DETAILS).count() == 2
        });
        assert!(fixture.desk.borrow().write.state.child_row_modal.open);
        assert_eq!(fixture.state.borrow().frappe_current_document_payload.as_ref().unwrap()["accounts"][0]["party"], "Other Buyer");

        let requests = server.requests.lock().unwrap();
        let details: Vec<_> = requests.iter().filter(|request| request.route == ACCOUNT_DETAILS).collect();
        assert_eq!(details.len(), 2);
        assert_eq!(serde_json::from_str::<Value>(&details[0].body).unwrap(), json!({
            "account":"Receivable - Co","company":"Co","posting_date":"2026-12-09",
            "party_type":"Customer","party":"Buyer","rounding_loss_allowance":0.05
        }));
        assert_eq!(serde_json::from_str::<Value>(&details[1].body).unwrap(), json!({
            "account":"Receivable - Co","company":"Co","posting_date":"2026-12-09",
            "party_type":"Customer","party":"Other Buyer","rounding_loss_allowance":0.05
        }));
    });
}

#[test]
fn new_exchange_rate_and_row_delete_recalculate_totals_without_rpc() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
        let mut doc = draft();
        doc["accounts"][0]["balance_in_account_currency"] = json!(100.123);
        doc["accounts"].as_array_mut().unwrap().push(json!({"doctype":CHILD,"name":"row-2","idx":2,
            "account":"Other - Co","balance_in_account_currency":10,"balance_in_base_currency":20,
            "new_exchange_rate":2,"new_balance_in_base_currency":20,"gain_loss":5,"zero_balance":0}));
        let fixture = fixture(&server, doc);
        let app = &fixture.app;
        let before = server.requests.lock().unwrap().len();

        app.invoke_frappe_grid_edit("accounts".into(), 0, "new_exchange_rate".into(), "2.015".into());
        events.until("new rate recalculated", || {
            fixture.state.borrow().frappe_current_document_payload.as_ref()
                .is_some_and(|doc| doc["accounts"][0]["new_balance_in_base_currency"].as_f64() == Some(201.75))
        });
        {
            let state = fixture.state.borrow();
            let doc = state.frappe_current_document_payload.as_ref().unwrap();
            assert_eq!(doc["accounts"][0]["gain_loss"].as_f64(), Some(1.75));
            assert_eq!(doc["total_gain_loss"].as_f64(), Some(6.75));
        }

        app.invoke_frappe_grid_select("accounts".into(), 1, true);
        app.invoke_frappe_grid_delete_selected("accounts".into());
        let state = fixture.state.borrow();
        let doc = state.frappe_current_document_payload.as_ref().unwrap();
        assert_eq!(doc["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(doc["total_gain_loss"].as_f64(), Some(1.75));
        assert_eq!(server.requests.lock().unwrap().len(), before);
    });
}

#[test]
fn account_details_require_company_and_posting_date_before_rpc() {
    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
        let mut doc = draft();
        doc["posting_date"] = Value::Null;
        let fixture = fixture(&server, doc);
        let app = &fixture.app;

        app.invoke_frappe_grid_edit("accounts".into(), 0, "account".into(), "Receivable - Co".into());
        events.until("missing posting date message", || app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_text(), "Please select Company and Posting Date to getting entries");
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != ACCOUNT_DETAILS));
    });
}

#[test]
fn invalid_rounding_loss_allowance_warns_and_blocks_save() {
    run_ui(|_| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message":{}})));
        let fixture = fixture(&server, draft());
        let app = &fixture.app;

        super::edit_header(app, &mut fixture.state.borrow_mut(), "rounding_loss_allowance", "Float", "1");
        assert!(app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_text(), "Rounding Loss Allowance should be between 0 and 1");

        fixture.state.borrow_mut().frappe_form_dirty = true;
        app.set_frappe_primary_action_text("Save".into());
        app.set_frappe_message_open(false);
        save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());
        assert!(app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_text(), "Rounding Loss Allowance should be between 0 and 1");
        assert!(app.get_frappe_form_save_failed());
        assert!(server.requests.lock().unwrap().iter().all(|request| request.route != SAVE));
    });
}

#[test]
fn saving_revaluation_sends_server_style_booked_unbooked_and_total_gain_loss() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            if request.route == SAVE {
                return DeskReply::json(json!({"docs":[{"doctype":DOCTYPE_NAME,"name":"ERR-1","docstatus":0}]}));
            }
            DeskReply::json(json!({"message":{}}))
        });
        let mut doc = draft();
        doc["accounts"] = json!([
            {"doctype":CHILD,"name":"row-1","idx":1,"account":"Receivable - Co","zero_balance":0,
                "new_exchange_rate":2.1,"new_balance_in_base_currency":210,"balance_in_base_currency":200,"gain_loss":0},
            {"doctype":CHILD,"name":"row-2","idx":2,"account":"Rounding - Co","zero_balance":1,
                "new_exchange_rate":0,"new_balance_in_base_currency":0,"balance_in_base_currency":0.02,"gain_loss":-0.02}
        ]);
        let fixture = fixture(&server, doc);
        let app = &fixture.app;
        fixture.state.borrow_mut().frappe_form_dirty = true;
        app.set_frappe_primary_action_text("Save".into());

        save_frappe_form(app, &mut fixture.state.borrow_mut(), &mut fixture.desk.borrow_mut());
        events.until("revaluation saved", || app.get_frappe_banner_text() == "Saved");

        let requests = server.requests.lock().unwrap();
        let save = requests.iter().find(|request| request.route == SAVE).unwrap();
        let args = form_args(&save.body);
        let sent: Value = serde_json::from_str(&args["doc"]).unwrap();
        assert_eq!(sent["accounts"][0]["gain_loss"].as_f64(), Some(10.0));
        assert_eq!(sent["accounts"][1]["gain_loss"].as_f64(), Some(-0.02));
        assert_eq!(sent["gain_loss_unbooked"].as_f64(), Some(10.0));
        assert_eq!(sent["gain_loss_booked"].as_f64(), Some(-0.02));
        assert_eq!(sent["total_gain_loss"].as_f64(), Some(9.98));
    });
}
