use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use slint::platform::{Key, WindowEvent};
use slint::Model;
use std::sync::atomic::{AtomicBool, Ordering};

const TAG: &str = "POST /api/method/frappe.desk.doctype.tag.tag.add_tag";
const COMMENT: &str = "POST /api/method/frappe.desk.form.utils.add_comment";
const COMMENT_READ: &str = "GET /api/resource/Comment/COMMENT-42";
const COMMENT_DELETE: &str = "POST /api/method/frappe.client.delete";
const DOCINFO: &str = "POST /api/method/frappe.desk.form.load.getdoc";
const ASSIGN: &str = "POST /api/method/frappe.desk.form.assign_to.add";
const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";
const MAP_DOCS: &str = "POST /api/method/frappe.model.mapper.map_docs";

#[test]
fn sidebar_actions_write_the_active_document_and_show_feedback() {
    run_ui(|events| {
        let posted = AtomicBool::new(false);
        let comment = json!({"name": "COMMENT-42", "owner": USER, "content": "Checked the stock count",
                             "reference_doctype": DOCTYPE, "reference_name": NAME});
        let server = DeskServer::new(move |request| match request.route.as_str() {
            COMMENT => {
                posted.store(true, Ordering::Relaxed);
                DeskReply::json(json!({"message": {"name": "COMMENT-42"}}))
            }
            COMMENT_READ => DeskReply::json(json!({"data": comment})),
            COMMENT_DELETE => {
                posted.store(false, Ordering::Relaxed);
                DeskReply::json(json!({"message": {}}))
            }
            "POST /api/method/frappe.client.get_list" if request.body.contains("\"Comment\"") => {
                DeskReply::json(json!({"message": if posted.load(Ordering::Relaxed) {
                    vec![comment.clone()]
                } else {
                    Vec::new()
                }}))
            }
            DOCINFO => DeskReply::json(json!({"docs": [document()], "docinfo": {}})),
            "GET /api/resource/ToDo/Task%20%2F%2042" => {
                DeskReply::json(json!({"data": document()}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        apply_router_route(app, fixture.desk.borrow().router.current(), false, false);
        app.window()
            .set_size(slint::LogicalSize::new(1440.0, 1000.0));
        app.show().unwrap();
        {
            let mut state = fixture.state.borrow_mut();
            let user = &mut state.frappe_boot.as_mut().unwrap()["user"];
            user["name"] = json!(USER);
            user["can_delete"] = json!(["Comment"]);
        }
        super::super::form::refresh_frappe_form(app, &mut fixture.state.borrow_mut(), NAME);
        events.until("loaded form", || app.get_frappe_document_name() == NAME);

        assert!(visible_element(app, "Tag").is_none());
        click_element(app, "Add Tags");
        click_element(app, "Tag");
        for text in [" audit-count ".into(), Key::Return.into()] {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text });
        }
        events.until("Tag added", || app.get_frappe_banner_text() == "Tag added");
        assert!(visible_element(app, "Tag").is_none());
        assert_eq!(
            app.get_frappe_form_tags().row_data(0).unwrap(),
            "audit-count"
        );

        click_element(app, "Assign To");
        events.until("assignment panel", || app.get_comment_panel_open());
        assert_eq!(app.get_comment_panel_tab(), 1);
        app.set_comment_panel_assign_user(USER.into());
        app.set_comment_panel_assign_desc("Review the count".into());
        click_element(app, "Add");
        let assignment_feedback = format!("Assigned to {USER}");
        events.until("assignment feedback", || {
            app.get_comment_panel_status() == assignment_feedback.as_str()
        });
        assert_eq!(app.get_frappe_banner_text(), assignment_feedback.as_str());
        app.set_comment_panel_open(false);

        app.set_frappe_comment_draft("Checked the stock count".into());
        click_element(app, "Comment");
        events.until("comment feedback", || {
            app.get_frappe_banner_text() == "Comment posted"
        });
        assert!(app.get_frappe_comment_draft().is_empty());
        assert_eq!(
            fixture.desk.borrow().write.state.collaboration.comments[0].name,
            "COMMENT-42"
        );

        events.until("posted comment action", || {
            visible_element(app, "Comment actions").is_some()
        });
        assert!(visible_element(app, "Delete comment").is_none());
        click_element(app, "Comment actions");
        click_element(app, "Delete comment");
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == COMMENT_DELETE));
        click_element(app, "Yes");
        events.until("comment deletion", || {
            app.get_frappe_banner_text() == "Comment deleted"
        });
        events.until("deleted comment leaves the timeline", || {
            fixture.state.borrow().desk_loads.form_enriched
                && visible_element(app, "Comment actions").is_none()
        });
        assert!(visible_element(app, "Yes").is_none());

        let requests = server.requests.lock().unwrap();
        let write_routes = [TAG, DOCINFO, ASSIGN, COMMENT, COMMENT_READ, COMMENT_DELETE];
        let actions: Vec<_> = requests
            .iter()
            .filter(|request| write_routes.contains(&request.route.as_str()))
            .collect();
        assert_eq!(
            actions
                .iter()
                .map(|request| request.route.as_str())
                .collect::<Vec<_>>(),
            write_routes
        );
        assert!(actions[0].body.contains("tag=audit-count"));
        assert!(actions[0].body.contains("dt=ToDo&dn=Task+%2F+42"));
        assert_eq!(
            serde_json::from_str::<Value>(&actions[1].body).unwrap(),
            json!({"doctype": DOCTYPE, "name": NAME})
        );
        assert!(actions[2].body.contains("assign_to_me=1"));
        assert!(actions[2].body.contains("doctype=ToDo&name=Task+%2F+42"));
        assert!(actions[3]
            .body
            .contains("reference_doctype=ToDo&reference_name=Task+%2F+42"));
        assert!(actions[3].body.contains("Checked+the+stock+count"));
        assert_eq!(actions[5].body, "doctype=Comment&name=COMMENT-42");
    });
}

#[test]
fn save_reports_missing_payload_server_failure_and_success() {
    run_ui(|events| {
        let save_attempts = std::sync::atomic::AtomicUsize::new(0);
        let server = DeskServer::new(move |request| match request.route.as_str() {
            SAVE if save_attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 => {
                DeskReply::json(
                    json!({"exc_type": "ValidationError", "message": "Desk rejected count"}),
                )
                .status("417 Expectation Failed")
            }
            SAVE => DeskReply::json(json!({"docs": [document()]})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;
        app.set_frappe_primary_action_text("Save".into());
        let save = || {
            super::super::form::save_frappe_form(
                app,
                &mut fixture.state.borrow_mut(),
                &mut fixture.desk.borrow_mut(),
            )
        };
        fixture.state.borrow_mut().frappe_form_dirty = true;
        fixture.state.borrow_mut().frappe_current_document_payload = None;
        save();
        events.until("missing payload feedback", || {
            app.get_frappe_banner_text().starts_with("Save failed:")
        });
        assert_eq!(
            app.get_frappe_banner_text(),
            "Save failed: Reload the document before saving."
        );
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == SAVE));

        fixture.state.borrow_mut().frappe_current_document_payload = Some(document());
        app.set_frappe_banner_text("".into());
        save();
        events.until("server validation failure", || {
            app.get_frappe_banner_text().starts_with("Save failed:")
        });
        assert!(fixture.state.borrow().frappe_form_dirty);
        assert!(!app.get_frappe_form_busy());

        save();
        events.until("save confirmation", || {
            app.get_frappe_banner_text() == "Saved"
        });
        assert!(!fixture.state.borrow().frappe_form_dirty);
        let requests = server.requests.lock().unwrap();
        let saves: Vec<_> = requests
            .iter()
            .filter(|request| request.route == SAVE)
            .collect();
        assert_eq!(saves.len(), 2);
        for request in saves {
            assert!(request.body.contains("action=Save"));
            assert!(request.body.contains("%22__unsaved%22%3A1"));
            assert!(request.body.contains("Check+the+stock+count"));
        }
    });
}

fn sales_invoice_metadata() -> Value {
    json!({"docs": [
        {"name": "Sales Invoice", "doctype": "DocType", "fields": [
            {"fieldname": "items", "fieldtype": "Table", "options": "Sales Invoice Item", "reqd": 1}
        ]},
        {"name": "Sales Invoice Item", "doctype": "DocType", "fields": [
            {"fieldname": "item_code", "fieldtype": "Link", "options": "Item", "reqd": 1, "in_list_view": 1},
            {"fieldname": "qty", "fieldtype": "Float", "reqd": 1, "in_list_view": 1},
            {"fieldname": "rate", "fieldtype": "Currency", "in_list_view": 1}
        ]}
    ]})
}

fn invoice_starter_row() -> Value {
    json!({
        "doctype": "Sales Invoice Item",
        "parentfield": "items",
        "parenttype": "Sales Invoice",
        "docstatus": 0,
        "__islocal": 1,
        "__unsaved": 1,
        "idx": 1
    })
}

fn invoice_with_items(items: Value) -> Value {
    json!({
        "doctype": "Sales Invoice",
        "docstatus": 0,
        "__islocal": 1,
        "items": items
    })
}

fn install_sales_invoice_fixture(fixture: &DeskFixture, document: Value) {
    let mut state = fixture.state.borrow_mut();
    state.frappe_doctypes = vec!["Sales Invoice".into()];
    state.frappe_active_doctype = 0;
    state.frappe_metadata.clear();
    state
        .frappe_metadata
        .insert("Sales Invoice".into(), sales_invoice_metadata());
    state.frappe_boot = Some(json!({"user": {"can_read": ["Sales Invoice"]}}));
    state.frappe_current_document.clear();
    state.frappe_current_document_payload = Some(document);
}

#[test]
fn get_items_from_drops_only_the_untouched_starter_row_before_map_docs() {
    run_ui(|events| {
        let server = DeskServer::new(move |request| match request.route.as_str() {
            MAP_DOCS => DeskReply::json(json!({"message": {
                "doctype": "Sales Invoice",
                "docstatus": 0,
                "items": []
            }})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::signed_in(
            &server.url,
            Route::NewForm {
                doctype: "Sales Invoice".into(),
            },
        );
        let app = &fixture.app;
        install_sales_invoice_fixture(
            &fixture,
            invoice_with_items(json!([invoice_starter_row()])),
        );

        page_head::invoice_source(
            app,
            &mut fixture.state.borrow_mut(),
            &mut fixture.desk.borrow_mut(),
            "Sales Order",
            "SO-1",
        );
        events.until("starter row map_docs request", || {
            !app.get_frappe_form_busy()
                && server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|request| request.route == MAP_DOCS)
        });

        let mut edited = invoice_starter_row();
        edited["qty"] = json!(2);
        install_sales_invoice_fixture(&fixture, invoice_with_items(json!([edited])));
        page_head::invoice_source(
            app,
            &mut fixture.state.borrow_mut(),
            &mut fixture.desk.borrow_mut(),
            "Sales Order",
            "SO-1",
        );
        events.until("edited row map_docs request", || {
            !app.get_frappe_form_busy()
                && server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|request| request.route == MAP_DOCS)
                    .count()
                    == 2
        });

        let requests = server.requests.lock().unwrap();
        let target_docs: Vec<Value> = requests
            .iter()
            .filter(|request| request.route == MAP_DOCS)
            .map(|request| {
                let body: Value = serde_json::from_str(&request.body).unwrap();
                serde_json::from_str(body["target_doc"].as_str().unwrap()).unwrap()
            })
            .collect();
        assert_eq!(target_docs.len(), 2);
        assert_eq!(target_docs[0]["items"], json!([]));
        assert_eq!(target_docs[1]["items"].as_array().unwrap().len(), 1);
        assert_eq!(target_docs[1]["items"][0]["qty"], json!(2));
    });
}
