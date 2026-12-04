use super::desktop_test_support::*;
use super::*;
use serde_json::json;

#[test]
fn desk_resolution_preserves_gl_entry_across_list_new_and_encoded_form() {
    run_ui(|_| {
        let fixture = DeskFixture::new(
            "http://127.0.0.1",
            crate::app_state::session_store(std::path::Path::new("route-state.json"), true),
            Route::Login,
        );
        let mut state = fixture.state.borrow_mut();
        state.frappe_doctypes.clear();
        state.frappe_boot = Some(json!({
            "user": {"can_read": ["GL Entry"]},
            "workspaces": {"pages": [{"name": "GL Entry"}]},
        }));
        let desk = fixture.desk.borrow();
        let cases = [
            (
                "/app/gl-entry/view/list",
                Route::List {
                    doctype: "GL Entry".into(),
                },
            ),
            (
                "/app/gl-entry/new?source=ledger",
                Route::NewForm {
                    doctype: "GL Entry".into(),
                },
            ),
            (
                "/app/gl-entry/ACC%252F2026%2F04%20%23close",
                Route::Form {
                    doctype: "GL Entry".into(),
                    name: "ACC%2F2026/04 #close".into(),
                },
            ),
        ];
        for (path, expected) in cases {
            let launch = crate::app_state::parse_launch_args([path.into()]).unwrap();
            assert_eq!(
                resolve_desk_path(launch.route.as_deref().unwrap(), &state, &desk),
                Some(expected)
            );
        }
    });
}

#[cfg(windows)]
#[test]
fn secondary_launch_delivers_encoded_route_to_the_running_window() {
    use crate::app_state::{acquire_single_instance, InstanceAcquisition};
    use crate::{handle_forwarded_route, LifecycleContext, LIFECYCLE_CONTEXT};

    run_ui(|events| {
        let server = DeskServer::new(|_| DeskReply::json(json!({"message": {}})));
        let fixture = DeskFixture::signed_in(
            &server.url,
            Route::List {
                doctype: "GL Entry".into(),
            },
        );
        LIFECYCLE_CONTEXT.with(|slot| {
            *slot.borrow_mut() = Some(LifecycleContext {
                app: fixture.app.as_weak(),
                state: fixture.state.clone(),
                desk: fixture.desk.clone(),
            });
        });
        let state =
            std::env::temp_dir().join(format!("khitmee-route-test-{}.json", std::process::id()));
        let InstanceAcquisition::Primary(primary) = acquire_single_instance(&state, None).unwrap()
        else {
            panic!("the test snapshot must own its pipe");
        };
        primary.start_listener(|path| {
            slint::invoke_from_event_loop(move || handle_forwarded_route(path)).unwrap()
        });
        let path = "/app/gl-entry/ACC%2F2026%20%23close";
        let launch = crate::app_state::parse_launch_args([path.into()]).unwrap();
        assert!(matches!(
            acquire_single_instance(&state, launch.route.as_deref()).unwrap(),
            InstanceAcquisition::Secondary
        ));
        events.until("forwarded form route", || {
            fixture.app.get_shell_desk_path() == path
        });
        assert_eq!(
            fixture.desk.borrow().router.current(),
            &Route::Form {
                doctype: "GL Entry".into(),
                name: "ACC/2026 #close".into(),
            }
        );
    });
}
