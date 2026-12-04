use super::desktop_test_support::*;
use super::*;
use serde_json::json;

#[test]
fn opening_a_list_row_fetches_the_selected_name_and_keeps_its_route() {
    run_ui(|events| {
        const GET_DOCUMENT: &str = "GET /api/resource/ToDo/Task%20%2F%2042";
        let server = DeskServer::new(|request| match request.route.as_str() {
            GET_DOCUMENT => DeskReply::json(json!({"data": document()})),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let profile =
            std::env::temp_dir().join(format!("khitmee-list-open-test-{}", std::process::id()));
        std::env::set_var("KHITMEE_ALLOW_MULTIPLE_INSTANCES", "1");
        std::env::set_var("KHITMEE_STATE_DIR", profile.join("state"));
        std::env::set_var("APPDATA", profile.join("roaming"));
        std::env::set_var("LOCALAPPDATA", profile.join("local"));
        crate::AFTER_CALLBACK_BINDINGS.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                let (app, state, desk) = crate::LIFECYCLE_CONTEXT.with(|slot| {
                    let slot = slot.borrow();
                    let context = slot.as_ref().unwrap();
                    (context.app.upgrade().unwrap(), context.state.clone(), context.desk.clone())
                });
                sign_in_fixture(&server.url, &state, &desk);
                let list = Route::List { doctype: DOCTYPE.into() };
                navigate_route(&app, &mut state.borrow_mut(), &mut desk.borrow_mut(), list.clone());
                {
                    let mut state = state.borrow_mut();
                    state.frappe_metadata.insert(DOCTYPE.into(), json!({
                        "docs": [{"name": DOCTYPE, "doctype": "DocType", "title_field": "description", "fields": []}]
                    }));
                    state.frappe_current_document = "Previously opened task".into();
                    state.frappe_current_document_payload = None;
                }
                app.window().set_size(slint::LogicalSize::new(1440.0, 1000.0));
                app.show().unwrap();
                app.invoke_frappe_open_row(NAME.into());
                assert_eq!(desk.borrow().router.current(), &Route::Form {
                    doctype: DOCTYPE.into(), name: NAME.into(),
                });
                assert_eq!(desk.borrow().router.previous(), Some(&list));
                assert_eq!(app.get_shell_desk_path(), "/app/todo/Task%20%2F%2042");
                events.until("selected row document", || {
                    state.borrow().frappe_current_document_payload.as_ref() == Some(&document())
                });
                assert!(visible_element(&app, "Check the stock count - Task / 42").is_some(),
                        "the loaded document title must appear in the form header");
                assert!(server.requests.lock().unwrap().iter().any(|request| request.route == GET_DOCUMENT));
            }));
        });
        crate::main().unwrap();
        crate::AFTER_CALLBACK_BINDINGS.with(|slot| assert!(slot.borrow().is_none()));
    });
}
