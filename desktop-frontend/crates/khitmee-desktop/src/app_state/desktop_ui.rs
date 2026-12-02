use std::cell::RefCell;
use std::rc::Rc;

use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, FullDeskControllers};

use super::{
    decide_after_validation, delete_stored_session, validate_sid, KeyringSessionStore,
    PostValidationDecision, StoredSession,
};

slint::slint! {
    #[edition = "1.19"]
    export { StartupSplash } from "../../ui/splash.slint";
    export { SettingsDialog } from "../../ui/settings.slint";
    export { Theme } from "../../ui/theme.slint";
}

pub(crate) const SETTINGS_ROUTE: &str = "/app/khitmee-settings";

pub(crate) fn focus(window: &slint::Window) {
    window.set_minimized(false);
    window.with_winit_window(|window| window.focus_window());
}

pub(crate) fn create_splash(
    app: &AppWindow,
    session: StoredSession,
    redirect_to: String,
) -> Result<StartupSplash, slint::PlatformError> {
    let splash = StartupSplash::new()?;
    splash.set_server(session.server_url.clone().into());
    let weak_app = app.as_weak();
    let weak_splash = splash.as_weak();
    splash.on_retry(move || {
        if let (Some(app), Some(splash)) = (weak_app.upgrade(), weak_splash.upgrade()) {
            check_saved_session(&app, &splash, session.clone(), redirect_to.clone());
        }
    });
    let weak_app = app.as_weak();
    let weak_splash = splash.as_weak();
    splash.on_sign_in(move || {
        if let (Some(app), Some(splash)) = (weak_app.upgrade(), weak_splash.upgrade()) {
            show_sign_in(&app, &splash, "");
        }
    });
    Ok(splash)
}

fn check_saved_session(
    app: &AppWindow,
    splash: &StartupSplash,
    session: StoredSession,
    redirect_to: String,
) {
    splash.set_connection_error("".into());
    let splash = splash.as_weak();
    crate::runtime::spawn_erp(
        app.as_weak(),
        move || {
            let validation = super::session::validation_from_result(validate_sid(
                &session.server_url,
                &session.sid,
            ));
            let decision = decide_after_validation(validation, &session, &redirect_to);
            let client = matches!(decision, PostValidationDecision::OpenRestoredRoute { .. })
                .then(|| khitmee_erp::ErpClient::from_session_cookie(&session.server_url, &session.sid))
                .transpose();
            (decision, client)
        },
        move |app, (decision, client)| {
            let Some(splash) = splash.upgrade() else {
                return;
            };
            match decision {
                PostValidationDecision::ShowOfflineRetry { message, .. } => {
                    splash.set_connection_error(message.into());
                }
                PostValidationDecision::ShowLoginPrefilled { .. } => {
                    show_sign_in(&app, &splash, "Session expired. Sign in again.");
                }
                PostValidationDecision::OpenRestoredRoute { user, .. } => {
                    if client.ok().flatten().is_some_and(|client| {
                        crate::frappe_core::integration::restore_saved_counter(&app, client, user)
                    }) && app.show().is_ok()
                    {
                        let _ = splash.hide();
                    } else {
                        show_sign_in(&app, &splash, "Sign in to continue.");
                    }
                }
            }
        },
    );
}

fn show_sign_in(app: &AppWindow, splash: &StartupSplash, message: &str) {
    app.set_login_error_message(message.into());
    if app.show().is_ok() {
        let _ = splash.hide();
    }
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
            if let Err(error) = delete_stored_session(&KeyringSessionStore::new()) {
                settings.set_sign_out_error(error.into());
                return;
            }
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
