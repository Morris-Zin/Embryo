use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, SharedString};
use khitmee_erp::{workspace::SessionInfo, ErpClient};
use crate::frappe_core::integration::AuthenticatedSession;

use crate::{AppWindow, FullDeskControllers};

use super::{
    decide_after_validation, decide_startup_auth, load_stored_session, validate_sid, EnvAuthConfig,
    PostValidationDecision, SessionCredentialStore, StartupAuthDecision,
};

slint::slint! {
    #[edition = "1.19"]
    export { SettingsDialog } from "../../ui/settings.slint";
    export { Theme } from "../../ui/theme.slint";
}

pub(crate) const SETTINGS_ROUTE: &str = "/app/khitmee-settings";

pub(crate) fn focus(window: &slint::Window) {
    window.set_minimized(false);
    window.with_winit_window(|window| window.focus_window());
}

pub(crate) fn restore_window(window: &slint::Window, saved: &super::WindowState) {
    window.set_size(slint::PhysicalSize::new(saved.width, saved.height));
    if let (Some(x), Some(y)) = (saved.x, saved.y) {
        #[cfg(windows)]
        let (x, y) = visible_window_position(x, y, saved.width, saved.height);
        window.set_position(slint::PhysicalPosition::new(x, y));
    }
    if saved.maximized {
        window.set_maximized(true);
    }
}

#[cfg(windows)]
fn visible_window_position(x: i32, y: i32, width: u32, height: u32) -> (i32, i32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};

    let width = i32::try_from(width).unwrap_or(i32::MAX);
    let height = i32::try_from(height).unwrap_or(i32::MAX);
    let rect = RECT { left: x, top: y, right: x.saturating_add(width), bottom: y.saturating_add(height) };
    let mut monitor_info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // Use the nearest monitor, including monitors with legitimate negative
    // coordinates. Keep the sidebar and header accessible after a display change.
    let available = unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut monitor_info) != 0
    };
    if !available {
        return (x, y);
    }
    let work = monitor_info.rcWork;
    (
        x.clamp(work.left, work.right.saturating_sub(width).max(work.left)),
        y.clamp(work.top, work.bottom.saturating_sub(height).max(work.top)),
    )
}

pub(crate) fn bind_saved_session_startup(
    app: &AppWindow,
    env_auth: EnvAuthConfig,
    redirect_to: String,
    store: Arc<dyn SessionCredentialStore>,
) {
    let weak_app = app.as_weak();
    app.on_startup_retry(move || {
        if let Some(app) = weak_app.upgrade() {
            check_saved_session(&app, env_auth.clone(), redirect_to.clone(), store.clone());
        }
    });
    let weak_app = app.as_weak();
    app.on_startup_sign_in(move || {
        if let Some(app) = weak_app.upgrade() {
            show_sign_in(&app, "");
        }
    });
}

fn check_saved_session(
    app: &AppWindow,
    env_auth: EnvAuthConfig,
    redirect_to: String,
    store: Arc<dyn SessionCredentialStore>,
) {
    app.set_startup_connection_error("".into());
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let stored = load_stored_session(store.as_ref()).unwrap_or_else(|error| {
                eprintln!("khitmee-desktop: {error}");
                None
            });
            let StartupAuthDecision::ValidateStoredSession { session } =
                decide_startup_auth(&env_auth, stored, &redirect_to)
            else {
                return SavedSessionOutcome::SignIn;
            };
            let validation = super::session::validation_from_result(validate_sid(
                &session.server_url,
                &session.sid,
            ));
            let decision = decide_after_validation(validation, &session, &redirect_to);
            match decision {
                PostValidationDecision::ShowOfflineRetry { message, .. } => {
                    SavedSessionOutcome::Offline(session.server_url, session.username, message)
                }
                PostValidationDecision::ShowLoginPrefilled { .. } => {
                    SavedSessionOutcome::Expired(session.server_url, session.username)
                }
                PostValidationDecision::OpenRestoredRoute { user, .. } => {
                    match ErpClient::from_session_sid(&session.server_url, &session.sid) {
                        Ok(client) => {
                            let info = SessionInfo {
                                user,
                                base_url: session.server_url,
                                full_name: session.full_name,
                                authenticated: true,
                            };
                            let defer_defaults = matches!(redirect_to.as_str(), "/app" | "/app/home");
                            SavedSessionOutcome::Authenticated(AuthenticatedSession::load(
                                client.with_verified_username(&info.user), info, defer_defaults,
                            ))
                        }
                        Err(error) => SavedSessionOutcome::Offline(
                            session.server_url, session.username, error.to_string(),
                        ),
                    }
                }
            }
        },
        move |app, outcome| {
            if !app.get_startup_connecting() {
                return;
            }
            match outcome {
                SavedSessionOutcome::Offline(server, user, message) => {
                    app.set_login_server_url(server.into());
                    app.set_login_username(user.into());
                    app.set_startup_connection_error(message.into());
                }
                SavedSessionOutcome::Expired(server, user) => {
                    app.set_login_server_url(server.into());
                    app.set_login_username(user.into());
                    show_sign_in(&app, "Session expired. Sign in again.");
                }
                SavedSessionOutcome::SignIn => show_sign_in(&app, ""),
                SavedSessionOutcome::Authenticated(authenticated) => {
                    crate::frappe_core::integration::attach_restored_session(&app, authenticated);
                    app.set_startup_connecting(false);
                }
            }
        },
    );
}

enum SavedSessionOutcome {
    SignIn,
    Offline(String, String, String),
    Expired(String, String),
    Authenticated(AuthenticatedSession),
}

fn show_sign_in(app: &AppWindow, message: &str) {
    app.set_login_error_message(message.into());
    app.set_current_screen(8);
    app.set_startup_connecting(false);
}

pub(crate) fn set_theme(
    app: &AppWindow,
    desk: &mut FullDeskControllers,
    preference: Option<bool>,
) -> Result<(), String> {
    let current = desk.workspace.dark_mode();
    let dark = match preference {
        Some(dark) if dark != current => desk.workspace.toggle_dark_mode()?,
        _ => current,
    };
    app.global::<crate::Theme>().set_dark(dark);
    Ok(())
}

pub(crate) fn apply_settings_theme(settings: &SettingsDialog, dark: bool) {
    settings.set_dark(dark);
    settings.global::<Theme>().set_dark(dark);
}

pub(crate) fn show_settings(
    app: &AppWindow,
    desk: &Rc<RefCell<FullDeskControllers>>,
) -> Result<SettingsDialog, slint::PlatformError> {
    let settings = SettingsDialog::new()?;
    let desk_ref = desk.borrow();
    settings.set_server(desk_ref.workspace.login.server_url.clone().into());
    settings.set_user(desk_ref.workspace.login.user_display_name().into());
    settings.set_app_version(env!("CARGO_PKG_VERSION").into());
    settings.set_signed_in(desk_ref.workspace.client().is_some());
    let dark = app.global::<crate::Theme>().get_dark();
    apply_settings_theme(&settings, dark);
    let weak_app = app.as_weak();
    let weak_settings = settings.as_weak();
    let weak_desk = Rc::downgrade(desk);
    settings.on_theme_changed(move |dark| {
        if let (Some(app), Some(settings), Some(desk)) =
            (weak_app.upgrade(), weak_settings.upgrade(), weak_desk.upgrade())
        {
            match set_theme(&app, &mut desk.borrow_mut(), Some(dark)) {
                Ok(()) => apply_settings_theme(&settings, dark),
                Err(error) => {
                    settings.set_sign_out_error(format!("Could not save theme. {error}").into());
                }
            }
        }
    });
    let weak_app = app.as_weak();
    let weak_settings = settings.as_weak();
    settings.on_sign_out(move || {
        if let (Some(app), Some(settings)) = (weak_app.upgrade(), weak_settings.upgrade()) {
            app.invoke_workspace_logout_clicked();
            let _ = settings.hide();
        }
    });
    if let Some(client) = desk_ref.workspace.client().cloned() {
        settings.set_server_versions("Loading server versions…".into());
        let weak_settings = settings.as_weak();
        crate::runtime::spawn_erp(
            app.as_weak(),
            move || {
                client
                    .get_method("frappe.utils.change_log.get_versions", &[])
                    .ok()
                    .and_then(|payload| format_versions(&payload))
            },
            move |_, versions| {
                if let Some(settings) = weak_settings.upgrade() {
                    settings.set_server_versions(
                        versions.unwrap_or_else(|| "Server versions unavailable".into()),
                    );
                }
            },
        );
    } else {
        settings.set_server_versions("Sign in to see server versions".into());
    }
    settings.show()?;
    Ok(settings)
}

fn format_versions(payload: &serde_json::Value) -> Option<SharedString> {
    let apps = payload.as_object()?;
    let versions = apps
        .iter()
        .filter_map(|(app, details)| {
            let title = details
                .get("title")
                .and_then(|value| value.as_str())
                .unwrap_or(app);
            let version = details.get("version")?.as_str()?;
            Some(format!("{title} {version}"))
        })
        .collect::<Vec<_>>();
    (!versions.is_empty()).then(|| versions.join("\n").into())
}
