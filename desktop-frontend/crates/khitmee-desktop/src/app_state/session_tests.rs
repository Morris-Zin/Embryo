use super::desktop_test_support::*;
use super::*;
use crate::app_state::desktop_ui::bind_saved_session_startup;
use crate::app_state::{load_stored_session, session_store, EnvAuthConfig};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const PATH: &str = "/app/todo/Task%20%2F%2042";
const AUTH: &str = "GET /api/method/frappe.auth.get_logged_user";
const LOGIN: &str = "POST /api/method/login";

#[test]
fn manual_login_persists_sid_and_relaunch_restores_route_after_validation_or_sign_in() {
    run_ui(|events| {
        let expired = Arc::new(AtomicBool::new(false));
        let revoked = expired.clone();
        let server = DeskServer::new(move |request| match request.route.as_str() {
            LOGIN => {
                revoked.store(false, Ordering::Relaxed);
                DeskReply::json(json!({"message": "Logged In", "full_name": "Desk Fixture"}))
                    .with_headers("Content-Type: application/json\r\nSet-Cookie: sid=fixture-sid; Path=/; HttpOnly\r\n")
            }
            AUTH if revoked.load(Ordering::Relaxed) => DeskReply::json(json!({"message": "Guest"})),
            AUTH => DeskReply::json(json!({"message": USER})),
            "GET /app" => DeskReply::boot(),
            "GET /api/resource/ToDo/Task%20%2F%2042" => {
                DeskReply::json(json!({"data": document()}))
            }
            _ => DeskReply::json(json!({"message": {}})),
        });
        let store = session_store(Path::new("session-regression-state.json"), true);
        let new_login = || {
            let fixture = DeskFixture::new(&server.url, store.clone(), Route::Login);
            fixture.desk.borrow_mut().pending_desk_path = Some(PATH.into());
            fixture
        };
        let sign_in = |app: &AppWindow| {
            app.set_login_password("fixture-password".into());
            app.set_login_remember_server(false);
            app.invoke_login_submitted();
        };
        let open_saved_session = |app: &AppWindow| {
            app.set_startup_connecting(true);
            bind_saved_session_startup(app, EnvAuthConfig::default(), PATH.into(), store.clone());
            app.invoke_startup_retry();
        };

        {
            let fixture = new_login();
            fixture.app.set_login_server_url(server.url.clone().into());
            fixture.app.set_login_username(USER.into());
            sign_in(&fixture.app);
            events.until("initial sign-in route", || {
                fixture.app.get_shell_desk_path() == PATH
            });
            let saved = load_stored_session(store.as_ref())
                .unwrap()
                .expect("manual login persisted the SID");
            assert_eq!(
                (
                    saved.server_url.as_str(),
                    saved.username.as_str(),
                    saved.sid.as_str()
                ),
                (server.url.as_str(), USER, SID)
            );
        }

        let starting_request_count = server.requests.lock().unwrap().len();
        {
            let fixture = new_login();
            open_saved_session(&fixture.app);
            events.until("stored SID route", || !fixture.app.get_startup_connecting());
            assert_eq!(fixture.app.get_shell_desk_path(), PATH);
            assert_eq!(
                fixture.desk.borrow().workspace.login.logged_user.as_deref(),
                Some(USER)
            );
            let requests = server.requests.lock().unwrap();
            let resumed = &requests[starting_request_count..];
            assert!(resumed.iter().any(|request| request.route == AUTH
                && request.cookie.as_deref() == Some("sid=fixture-sid")));
            assert!(!resumed.iter().any(|request| request.route == LOGIN));
        }

        expired.store(true, Ordering::Relaxed);
        let fixture = new_login();
        open_saved_session(&fixture.app);
        events.until("expired session sign-in", || {
            !fixture.app.get_startup_connecting()
        });
        assert_eq!(fixture.app.get_current_screen(), Route::Login.screen_id());
        assert_eq!(fixture.app.get_login_username(), USER);
        assert_eq!(fixture.app.get_login_server_url(), server.url.as_str());
        assert_eq!(
            fixture.app.get_login_error_message(),
            "Session expired. Sign in again."
        );
        assert!(fixture.app.get_login_password().is_empty());
        sign_in(&fixture.app);
        events.until("post-expiry sign-in route", || {
            fixture.app.get_shell_desk_path() == PATH
        });
    });
}
