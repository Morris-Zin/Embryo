use super::desktop_test_support::*;
use super::*;
use serde_json::{json, Value};
use slint::Model;

const TAG: &str = "POST /api/method/frappe.desk.doctype.tag.tag.add_tag";
const COMMENT: &str = "POST /api/method/frappe.desk.form.utils.add_comment";
const DOCINFO: &str = "POST /api/method/frappe.desk.form.load.getdoc";
const ASSIGN: &str = "POST /api/method/frappe.desk.form.assign_to.add";
const SAVE: &str = "POST /api/method/frappe.desk.form.save.savedocs";

#[test]
fn sidebar_actions_write_the_active_document_and_show_feedback() {
    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            COMMENT => DeskReply::json(json!({"message": {"name": "COMMENT-42"}})),
            DOCINFO => DeskReply::json(json!({"docs": [document()], "docinfo": {}})),
            "GET /api/resource/ToDo/Task%20%2F%2042" => {
                DeskReply::json(json!({"data": document()}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let fixture = DeskFixture::saved_form(&server.url);
        let app = &fixture.app;

        app.invoke_frappe_tag_added(" audit-count ".into());
        events.until("Tag added", || app.get_frappe_banner_text() == "Tag added");
        assert_eq!(
            app.get_frappe_form_tags().row_data(0).unwrap(),
            "audit-count"
        );

        app.invoke_frappe_assignment_requested();
        events.until("assignment panel", || app.get_comment_panel_open());
        assert_eq!(app.get_comment_panel_tab(), 1);
        app.invoke_comment_panel_add_assignment(USER.into(), "Review the count".into());
        let assignment_feedback = format!("Assigned to {USER}");
        events.until("assignment feedback", || {
            app.get_comment_panel_status() == assignment_feedback.as_str()
        });
        assert_eq!(app.get_frappe_banner_text(), assignment_feedback.as_str());

        app.set_frappe_comment_draft("Checked the stock count".into());
        app.invoke_frappe_comment_submitted(app.get_frappe_comment_draft());
        events.until("comment feedback", || {
            app.get_frappe_banner_text() == "Comment posted"
        });
        assert!(app.get_frappe_comment_draft().is_empty());
        assert_eq!(
            fixture.desk.borrow().write.state.collaboration.comments[0].name,
            "COMMENT-42"
        );

        let requests = server.requests.lock().unwrap();
        let write_routes = [TAG, DOCINFO, ASSIGN, COMMENT];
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
