use super::desktop_test_support::*;
use super::*;
use serde_json::json;

#[test]
fn opening_a_list_row_fetches_the_selected_name_and_keeps_its_route() {
    run_ui(|events| {
        let path = "GET /api/resource/ToDo/Task%20%2F%2042";
        let server = DeskServer::new(move |request| {
            if request.route == path {
                DeskReply::json(json!({"data": document()}))
            } else {
                DeskReply::json(json!({"message": {}}))
            }
        });
        let list = Route::List {
            doctype: DOCTYPE.into(),
        };
        let fixture = DeskFixture::signed_in(&server.url, list.clone());
        fixture.state.borrow_mut().frappe_current_document = "Previously opened task".into();
        fixture.state.borrow_mut().frappe_current_document_payload = None;
        open_frappe_list_document(
            &fixture.app,
            &mut fixture.state.borrow_mut(),
            &mut fixture.desk.borrow_mut(),
            NAME.into(),
        );
        assert_eq!(
            fixture.desk.borrow().router.current(),
            &Route::Form {
                doctype: DOCTYPE.into(),
                name: NAME.into()
            }
        );
        assert_eq!(fixture.desk.borrow().router.previous(), Some(&list));
        assert_eq!(
            fixture.app.get_shell_desk_path(),
            "/app/todo/Task%20%2F%2042"
        );
        events.until("selected row document", || {
            fixture
                .state
                .borrow()
                .frappe_current_document_payload
                .as_ref()
                == Some(&document())
        });
        assert!(server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.route == path));
    });
}
