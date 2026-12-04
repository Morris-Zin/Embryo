use super::desktop_test_support::*;
use super::*;
use serde_json::json;

fn lifecycle_routes() -> [(&'static str, Route); 5] {
    [
        (
            "/app/gl-entry/ACC%2F2026%20%23close",
            Route::Form {
                doctype: "GL Entry".into(),
                name: "ACC/2026 #close".into(),
            },
        ),
        (
            "/app/print/gl-entry/ACC%2F2026?print-format=Ledger%20Copy",
            Route::Print {
                doctype: "GL Entry".into(),
                name: "ACC/2026".into(),
                format: "Ledger Copy".into(),
            },
        ),
        (
            "/app/todo/view/kanban/Dispatch%20Board",
            Route::Kanban {
                doctype: DOCTYPE.into(),
                board: "Dispatch Board".into(),
            },
        ),
        ("/app/khitmee-sales", Route::Counter(0)),
        ("/app/khitmee-stock-transfer", Route::Counter(1)),
    ]
}

fn assert_lifecycle_route(fixture: &DeskFixture, path: &str, expected: &Route) {
    assert_eq!(fixture.app.get_shell_desk_path(), path);
    assert_eq!(
        fixture.app.get_current_screen(),
        expected.screen_id(),
        "{path}"
    );
    let desk = fixture.desk.borrow();
    assert_eq!(desk.router.current(), expected, "{path}");
    match expected {
        Route::Print { name, format, .. } => {
            assert_eq!(&desk.active_document, name);
            assert_eq!(&desk.views.print_preview.active_print_format, format);
        }
        Route::Kanban { board, .. } => assert_eq!(&desk.views.kanban.active_board_name, board),
        _ => {}
    }
}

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
fn secondary_launch_delivers_route_specific_state_to_the_running_window() {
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
        for (path, expected) in lifecycle_routes() {
            let launch = crate::app_state::parse_launch_args([path.into()]).unwrap();
            assert!(matches!(
                acquire_single_instance(&state, launch.route.as_deref()).unwrap(),
                InstanceAcquisition::Secondary
            ));
            events.until(path, || {
                fixture.app.get_current_screen() == expected.screen_id()
            });
            assert_lifecycle_route(&fixture, path, &expected);
        }
    });
}

#[test]
fn validated_saved_session_restores_route_specific_state() {
    use crate::app_state::{
        desktop_ui::bind_saved_session_startup, load_state, save_state_atomic, save_stored_session,
        session_store, DesktopState, EnvAuthConfig, StoredSession,
    };

    run_ui(|events| {
        let server = DeskServer::new(|request| match request.route.as_str() {
            "GET /api/method/frappe.auth.get_logged_user" => {
                DeskReply::json(json!({"message": USER}))
            }
            "GET /app" => DeskReply::boot(),
            _ => DeskReply::json(json!({"message": {}})),
        });
        let path = std::env::temp_dir().join(format!(
            "khitmee-restore-route-test-{}.json",
            std::process::id()
        ));
        let store = session_store(&path, true);
        save_stored_session(
            store.as_ref(),
            &StoredSession::new(&server.url, USER, SID, None),
        )
        .unwrap();
        for (desk_path, expected) in lifecycle_routes() {
            save_state_atomic(
                &path,
                &DesktopState {
                    last_route: crate::app_state::route_to_frappe_path(&expected),
                    doctype_names: vec![DOCTYPE.into(), "GL Entry".into()],
                    ..DesktopState::default()
                },
            )
            .unwrap();
            let snapshot = load_state(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            assert_eq!(snapshot.last_route, desk_path);

            let fixture = DeskFixture::new(&server.url, store.clone(), Route::Login);
            fixture.desk.borrow_mut().saved_route_tables = snapshot.route_tables();
            fixture.desk.borrow_mut().pending_desk_path = Some(snapshot.last_route.clone());
            fixture.app.set_startup_connecting(true);
            bind_saved_session_startup(
                &fixture.app,
                EnvAuthConfig::default(),
                snapshot.last_route,
                store.clone(),
            );
            fixture.app.invoke_startup_retry();
            events.until(desk_path, || !fixture.app.get_startup_connecting());
            assert_lifecycle_route(&fixture, desk_path, &expected);
        }
    });
}
