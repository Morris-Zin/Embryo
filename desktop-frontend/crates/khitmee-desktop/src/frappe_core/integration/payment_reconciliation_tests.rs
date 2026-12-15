use super::super::desktop_test_support::{run_ui, DeskFixture, DeskReply, DeskServer};
use super::*;
use crate::frappe_core::router::Route;
use std::collections::HashMap;

const LOAD: &str = "POST /api/method/frappe.desk.form.load.getdoc";
const DOC_METHOD: &str = "POST /api/method/run_doc_method";
const SEARCH: &str = "POST /api/method/frappe.desk.search.search_link";

fn form(body: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://fixture/?{body}")).unwrap().query_pairs().into_owned().collect()
}

fn fixture(server: &DeskServer) -> DeskFixture {
    let fixture = DeskFixture::signed_in(&server.url, Route::Form { doctype: DOCTYPE.into(), name: DOCTYPE.into() });
    let mut state = fixture.state.borrow_mut();
    state.frappe_doctypes[0] = DOCTYPE.into();
    state.frappe_boot = Some(json!({"party_account_types":{"Customer":"Receivable","Supplier":"Payable","Employee":"Payable"},
        "user":{"defaults":{"company":["Co"]},"can_write":[DOCTYPE]}}));
    state.frappe_metadata.insert(DOCTYPE.into(), json!({"docs":[
        {"doctype":"DocType","name":DOCTYPE,"issingle":1,"fields":[
            {"fieldname":"payments","label":"Payments","fieldtype":"Table","options":"Payment"},
            {"fieldname":"invoices","label":"Invoices","fieldtype":"Table","options":"Invoice"},
            {"fieldname":"allocation","label":"Allocation","fieldtype":"Table","options":"Allocation"}]},
        {"doctype":"DocType","name":"Payment","fields":[{"fieldname":"reference_name","fieldtype":"Data","in_list_view":1}]},
        {"doctype":"DocType","name":"Invoice","fields":[{"fieldname":"invoice_number","fieldtype":"Data","in_list_view":1}]},
        {"doctype":"DocType","name":"Allocation","fields":[{"fieldname":"allocated_amount","fieldtype":"Currency","in_list_view":1}]}
    ]}));
    drop(state);
    fixture
}

#[test]
fn payment_reconciliation_onload_link_queries_party_and_running_job() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let response = match request.route.as_str() {
                LOAD => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"doctype":DOCTYPE,"name":DOCTYPE}));
                    json!({"docs":[{"doctype":DOCTYPE,"name":DOCTYPE,"company":"Previous","party":"Old","party_type":"Supplier",
                        (ACCOUNT):"Old Account","invoices":[{}],"allocation":[{}]}]})
                }
                route if route.ends_with(DIMENSIONS) => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert!(matches!(args["company"].as_str(), Some("Co" | "Other Co")));
                    json!({"message":[{"fieldname":"branch","filters":{"company":args["company"],"is_group":0}}]})
                }
                route if route.ends_with("erpnext.accounts.party.get_party_account") => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(),
                        json!({"company":"Co","party_type":"Customer","party":"C-1","include_advance":1}));
                    json!({"message":["Debtors","Advances"]})
                }
                DOC_METHOD => {
                    let form = form(&request.body);
                    assert_eq!(form["method"], "is_auto_process_enabled");
                    let doc: Value = serde_json::from_str(&form["docs"]).unwrap();
                    if doc["party"] == "C-1" {
                        assert_eq!(party_filter(&doc), json!({"company":"Co","party_type":"Customer","party":"C-1",(ACCOUNT):"Debtors"}));
                        return DeskReply::json(json!({"message":1}));
                    }
                    assert!(doc["party"] == "" || doc["party_type"] == "Supplier");
                    json!({"message":0})
                }
                route if route.ends_with(RUNNING) => {
                    assert_eq!(serde_json::from_str::<Value>(&request.body).unwrap(), json!({"for_filter":{
                        "company":"Co","party_type":"Customer","party":"C-1",(ACCOUNT):"Debtors"}}));
                    json!({"message":"JOB-1"})
                }
                route if route.starts_with("GET /api/method/frappe.desk.search.search_link?") => {
                    let search = form(route.split_once('?').unwrap().1);
                    if search["link_fieldname"] == "party" {
                        assert_eq!(search["doctype"], "Customer");
                        return DeskReply::json(json!({"message":[{"value":"C-1","description":""}]}));
                    }
                    let filters: Value = serde_json::from_str(&search["filters"]).unwrap();
                    match search["link_fieldname"].as_str() {
                        "party_type" => assert_eq!(filters, json!({"name":["in",["Customer","Employee","Supplier"]]})),
                        "branch" | "cost_center" => assert_eq!(filters, json!({"company":"Co","is_group":0})),
                        ACCOUNT => assert_eq!(filters, json!({"company":"Co","is_group":0,"account_type":"Receivable","root_type":"Asset"})),
                        other => panic!("Unexpected Link search {other}"),
                    }
                    json!({"message":[{"value":"Match","description":""}]})
                }
                "POST /api/method/frappe.client.validate_link_and_fetch" => {
                    let args = form(&request.body);
                    assert_eq!(args["doctype"], "Customer");
                    assert_eq!(args["docname"], "C-1");
                    assert_eq!(args["reference_doctype"], DOCTYPE);
                    json!({"message":{"name":"C-1"}})
                }
                _ => json!({}),
            };
            DeskReply::json(response)
        });
        let fixture = fixture(&server);
        let app = &fixture.app;
        refresh_frappe_form(app, &mut fixture.state.borrow_mut(), DOCTYPE);
        events.until("onload dimensions", || fixture.state.borrow().desk_loads.reconciliation_dimensions.is_some());
        let doc = || fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        let edit = |key, value| edit_header(app, &mut fixture.state.borrow_mut(), &fixture.desk.borrow(), key, "Link", value);
        assert_eq!(party_filter(&doc()), json!({"company":"Co","party_type":"","party":"",(ACCOUNT):""}));
        assert_eq!(doc()["invoices"], json!([]));
        assert!(!app.get_frappe_show_primary_action());
        assert!(edit("party_type", "Customer"));
        app.invoke_frappe_link_search("party".into(), "Party".into(), "Customer".into(), "".into());
        events.until("party search result", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
        app.invoke_link_popup_option_selected("C-1".into());
        events.until("running reconciliation job", || app.get_frappe_banner_text().contains("JOB-1"));
        assert_eq!(doc()["default_advance_account"], "Advances");
        assert_eq!(app.get_frappe_form_custom_buttons().iter().collect::<Vec<_>>(), [SharedString::from(FETCH)]);
        for (key, target) in [("party_type","DocType"),(ACCOUNT,"Account"),("cost_center","Cost Center"),("branch","Branch")] {
            app.invoke_frappe_link_search(key.into(), key.into(), target.into(), "".into());
            events.until("filtered link result", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
            app.invoke_link_popup_dismissed();
        }
        assert!(edit("party_type", "Supplier"));
        assert_eq!(doc()["party"], "");
        assert_eq!(doc()[ACCOUNT], "");
        assert_eq!(doc()["allocation"], json!([]));
        assert!(edit(ACCOUNT, "Debtors"));
        fixture.state.borrow_mut().frappe_current_document_payload.as_mut().unwrap()["invoices"] = json!([{"invoice_number":"I-1"}]);
        assert!(edit("party_type", "Customer"));
        assert_eq!(doc()[ACCOUNT], "Debtors");
        assert_eq!(doc()["invoices"], json!([{"invoice_number":"I-1"}]));
        assert!(edit("company", "Other Co"));
        assert_eq!(doc()["company"], "Other Co");
        assert_eq!(doc()["party_type"], "Customer");
        events.until("new company dimensions", || fixture.state.borrow().desk_loads.reconciliation_dimensions
            .as_ref().is_some_and(|(company, _)| company == "Other Co"));
        assert!(edit("company", "Co"));
        assert!(edit("party_type", "Customer"));
        assert!(edit("party", "C-1"));
        events.until("job link restored", || app.get_frappe_reconciliation_job() == "JOB-1");
        app.invoke_frappe_action_selected("Open Reconciliation Job".into());
        assert_eq!(fixture.desk.borrow().router.current(), &Route::Form {
            doctype: "Process Payment Reconciliation".into(), name: "JOB-1".into(),
        });
    });
}

#[test]
fn payment_reconciliation_fetch_allocates_edits_and_posts() {
    run_ui(|events| {
        let server = DeskServer::new(|request| {
            let response = match request.route.as_str() {
                LOAD => json!({"docs":[{"doctype":DOCTYPE,"name":DOCTYPE,"invoice_limit":50,"payment_limit":50}]}),
                SEARCH => {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(args["filters"], json!({"company":"Co","is_group":0}));
                    json!({"message":[{"value":"FX","description":""}]})
                }
                DOC_METHOD => {
                    let form = form(&request.body);
                    let mut doc: Value = serde_json::from_str(&form["docs"]).unwrap();
                    match form["method"].as_str() {
                        "get_unreconciled_entries" => {
                            assert_eq!(doc["from_invoice_date"], "2026-01-01");
                            assert_eq!(doc["maximum_payment_amount"].as_f64(), Some(100.0));
                            assert_eq!(doc["payment_limit"], 25);
                            assert_eq!(doc["cost_center"], "Shop");
                            assert_eq!(doc["allocation"], json!([]));
                            if doc["invoice_name"] == "I-absent" {
                                doc["invoices"] = json!([]);
                                doc["payments"] = json!([]);
                                return DeskReply::json(json!({"docs":[doc]}));
                            }
                            doc["invoices"] = json!([{"invoice_number":"I-1"},{"invoice_number":"I-2","name":"i2"}]);
                            doc["payments"] = json!([{"reference_name":"P-1","amount":60,"name":"p1"},{"reference_name":"P-2","amount":20}]);
                        }
                        "allocate_entries" => {
                            let args: Value = serde_json::from_str(&form["args"]).unwrap();
                            if doc["invoices"][1]["__checked"] == 1 {
                                assert_eq!(args["invoices"], json!([doc["invoices"][1]]));
                                assert_eq!(args["payments"], json!([doc["payments"][0]]));
                            } else {
                                assert_eq!(args["invoices"], doc["invoices"]);
                                assert_eq!(args["payments"], doc["payments"]);
                            }
                            assert_eq!(serde_json::from_str::<Value>(&form["invoices"]).unwrap(), args["invoices"]);
                            doc["allocation"] = json!([
                                {"name":"a1","reference_name":"P-1","invoice_number":"I-2","amount":60,"allocated_amount":50,
                                    "difference_amount":0,"difference_account":"FX-1","gain_loss_posting_date":"2026-01-02"},
                                {"name":"a2","reference_name":"P-2","invoice_number":"I-1","amount":20,"allocated_amount":20,
                                    "difference_amount":-0.75,"difference_account":"FX-2","gain_loss_posting_date":"2026-01-04"}
                            ]);
                        }
                        "calculate_difference_on_allocation_change" => {
                            let args: Value = serde_json::from_str(&form["args"]).unwrap();
                            assert_eq!(args["payment_entry"], json!([doc["payments"][0]]));
                            assert_eq!(args["invoice"], json!([doc["invoices"][1]]));
                            assert_eq!(args["allocated_amount"].as_f64(), Some(40.0));
                            assert_eq!(doc["allocation"][0]["amount"].as_f64(), Some(60.0));
                            return DeskReply::json(json!({"docs":[doc],"message":2.5}));
                        }
                        "reconcile" => {
                            assert_eq!(doc["allocation"][0]["difference_account"], "FX");
                            assert_eq!(doc["allocation"][0]["gain_loss_posting_date"], "2026-01-03");
                            assert_eq!(doc["allocation"][0]["difference_amount"], 2.5);
                            assert_eq!(doc["allocation"][1]["difference_account"], "FX-2");
                            assert_eq!(doc["allocation"][1]["gain_loss_posting_date"], "2026-01-04");
                            assert_eq!(doc["allocation"][1]["difference_amount"], -0.75);
                            doc["invoices"] = json!([{"invoice_number":"I-1"}]);
                            doc["payments"] = json!([]);
                            let messages = json!([json!({"message":"Successfully Reconciled"}).to_string()]);
                            return DeskReply::json(json!({"docs":[doc],"_server_messages":messages.to_string()}));
                        }
                        "is_auto_process_enabled" => return DeskReply::json(json!({"message":0})),
                        method => panic!("Unexpected document method {method}"),
                    }
                    json!({"docs":[doc]})
                }
                _ => json!({"message":[]}),
            };
            DeskReply::json(response)
        });
        let fixture = fixture(&server);
        let app = &fixture.app;
        refresh_frappe_form(app, &mut fixture.state.borrow_mut(), DOCTYPE);
        events.until("loaded form", || app.get_frappe_document_name() == DOCTYPE);
        for (key, fieldtype, value) in [(ACCOUNT,"Link","Debtors"),("from_invoice_date","Date","2026-01-01"),
            ("maximum_payment_amount","Currency","100"),("payment_limit","Int","25"),("cost_center","Link","Shop")] {
            let mut state = fixture.state.borrow_mut();
            if !edit_header(app, &mut state, &fixture.desk.borrow(), key, fieldtype, value) {
                assert!(edit_frappe_form_field(app, &mut state, key, fieldtype, value));
            }
        }
        assert!(!app.get_frappe_form_dirty());
        assert!(fixture.state.borrow().frappe_form_dirty);
        app.invoke_frappe_action_selected(FETCH.into());
        events.until("fetched entries", || app.get_frappe_form_custom_buttons().row_count() == 2);
        assert!(!app.get_frappe_form_dirty());
        app.invoke_frappe_action_selected(ALLOCATE.into());
        events.until("default allocation", || app.get_frappe_form_custom_buttons().row_count() == 3);
        app.invoke_frappe_grid_select("invoices".into(), 1, true);
        app.invoke_frappe_grid_select("payments".into(), 0, true);
        app.invoke_frappe_action_selected(ALLOCATE.into());
        events.until("selected allocation", || !app.get_frappe_form_busy());
        assert!(app.get_frappe_child_tables().iter().all(|table| !table.show_add_row && !table.can_delete));
        app.invoke_frappe_grid_edit("allocation".into(), 0, "allocated_amount".into(), "40".into());
        events.until("allocation difference", || !app.get_frappe_form_busy());
        app.invoke_frappe_action_selected(RECONCILE.into());
        assert_eq!(app.get_quick_entry_prompt_title(), DIFFERENCE);
        {
            let quick = &fixture.desk.borrow().write.state.quick_entry;
            assert_eq!(quick.description, "New Journal Entry will be posted for the difference amount. The Posting Date can be modified.");
            assert_eq!(quick.fields.iter().map(|field| field.key.as_str()).collect::<Vec<_>>(), vec![
                "reference_name:0", "gain_loss_posting_date:0", "difference_account:0", "difference_amount:0",
                "reference_name:1", "gain_loss_posting_date:1", "difference_account:1", "difference_amount:1",
            ]);
            assert_eq!(quick.fields[0].label, "Voucher No");
            assert!(quick.fields[0].read_only);
            assert!(!quick.fields[0].required);
            assert_eq!(quick.fields[1].label, "Posting Date");
            assert!(quick.fields[1].required);
            assert_eq!(quick.fields[1].value, "2026-01-02");
            assert_eq!(quick.fields[2].label, "Difference Account");
            assert_eq!(quick.fields[2].fieldtype, "Link");
            assert_eq!(quick.fields[2].options, "Account");
            assert_eq!(quick.fields[2].value, "FX-1");
            assert_eq!(quick.fields[3].label, "Difference Amount");
            assert_eq!(quick.fields[3].fieldtype, "Currency");
            assert!(quick.fields[3].read_only);
            assert_eq!(quick.fields[3].value, "2.5");
            assert_eq!(quick.fields[4].value, "P-2");
            assert_eq!(quick.fields[7].value, "-0.75");
            assert_eq!(quick.draft_doc["difference_amount:1"], json!(-0.75));
        }
        app.invoke_quick_entry_field_edited("gain_loss_posting_date:0".into(), "".into());
        app.invoke_quick_entry_save_clicked();
        assert!(app.get_quick_entry_open());
        assert_eq!(app.get_quick_entry_error(), "Posting Date is required.");
        app.invoke_quick_entry_link_search_requested("difference_account:0".into(), "Account".into());
        events.until("difference account link", || !fixture.desk.borrow().write.state.link_popup.options.is_empty());
        app.invoke_link_popup_option_selected("FX".into());
        app.invoke_quick_entry_field_edited("gain_loss_posting_date:0".into(), "2026-01-03".into());
        app.invoke_quick_entry_save_clicked();
        events.until("reconciliation message", || app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_text(), "Successfully Reconciled");
        let doc = fixture.state.borrow().frappe_current_document_payload.clone().unwrap();
        assert_eq!(doc["invoices"], json!([{"invoice_number":"I-1"}]));
        assert_eq!(doc["payments"], json!([]));
        assert_eq!(doc["allocation"], json!([]));
        app.set_frappe_message_open(false);
        edit_header(app, &mut fixture.state.borrow_mut(), &fixture.desk.borrow(), "invoice_name", "Data", "I-absent");
        events.until("no outstanding entries", || app.get_frappe_message_open());
        assert_eq!(app.get_frappe_message_text(), "No Unreconciled Invoices and Payments found for this party and account");
    });
}
