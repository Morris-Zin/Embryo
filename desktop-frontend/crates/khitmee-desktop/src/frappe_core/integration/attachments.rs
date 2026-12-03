use super::{
    active_frappe_doctype, friendly_message, show_alert, spawn_erp, sync_write_dialogs_to_ui,
    with_desk_state, AppWindow, ErpClient, FormView, FullDeskControllers, PilotState, Route,
};
use khitmee_erp::write_path::AttachmentInfo;
use slint::ComponentHandle;
use std::collections::HashSet;
use std::path::PathBuf;

type Target = (u64, String, String);
pub(super) type PendingAttachments = HashSet<Target>;

pub(super) enum Action {
    Upload { path: PathBuf, is_private: bool },
    Refresh,
}

enum Update {
    Uploaded(AttachmentInfo),
    Refreshed(Vec<AttachmentInfo>),
}

impl Action {
    fn progress(&self) -> &'static str {
        match self {
            Self::Upload { .. } => "Uploading attachment…",
            Self::Refresh => "Refreshing attachments…",
        }
    }

    fn worker_job(
        self,
        client: ErpClient,
        doctype: String,
        name: String,
    ) -> impl FnOnce() -> Result<Update, String> + Send + 'static {
        move || match self {
            Self::Upload { path, is_private } => client
                .upload_file_path(&doctype, &name, &path, is_private, None)
                .map(Update::Uploaded)
                .map_err(|err| {
                    format!("Could not attach file: {}", friendly_message(err.as_ref()))
                }),
            Self::Refresh => client
                .list_attachments(&doctype, &name)
                .map(Update::Refreshed)
                .map_err(|err| {
                    format!(
                        "Could not refresh attachments: {}",
                        friendly_message(err.as_ref())
                    )
                }),
        }
    }
}

struct Request {
    view: FormView,
    target: Target,
}

impl Request {
    fn begin(
        desk: &mut FullDeskControllers,
        screen: i32,
        doctype: &str,
        name: &str,
    ) -> Result<Self, &'static str> {
        let view = FormView::capture(desk, screen);
        if name.is_empty()
            || screen != view.route.screen_id()
            || !matches!(
                &view.route,
                Route::Form { doctype: route_doctype, name: route_name }
                    if route_doctype == doctype && route_name == name
            )
        {
            return Err("Open a saved document first.");
        }
        let target = (view.session, doctype.to_owned(), name.to_owned());
        if desk.pending_attachments.contains(&target) {
            return Err("An attachment operation is already pending for this document.");
        }
        if !desk.form_draft.begin_operation() {
            return Err("Wait for the current form operation to finish.");
        }
        desk.pending_attachments.insert(target.clone());
        Ok(Self { view, target })
    }

    fn finish(
        self,
        desk: &mut FullDeskControllers,
        screen: i32,
        doctype: &str,
        name: &str,
    ) -> bool {
        // Release the document even when the originating form or login has closed.
        let (_, request_doctype, request_name) = &self.target;
        desk.pending_attachments.remove(&self.target)
            && request_doctype == doctype
            && request_name == name
            && self.view.finish_operation(desk, screen, || {})
    }
}

pub(super) fn reset_panel(app: &AppWindow) {
    app.set_comment_panel_open(false);
    app.set_comment_panel_attachment_progress("".into());
    app.set_comment_panel_attach_path("".into());
}

pub(super) fn start(
    app: &AppWindow,
    state: &PilotState,
    desk: &mut FullDeskControllers,
    action: Action,
) {
    let Some(client) = state.erp_client.clone() else {
        show_alert("Sign in to manage attachments.", "red");
        return;
    };
    let doctype = active_frappe_doctype(state);
    let name = &state.frappe_current_document;
    let request = match Request::begin(desk, app.get_current_screen(), doctype, name) {
        Ok(request) => request,
        Err(message) => {
            show_alert(message, "red");
            return;
        }
    };
    app.set_frappe_form_busy(true);
    app.set_comment_panel_attachment_progress(action.progress().into());
    let job = action.worker_job(client, doctype.to_owned(), name.clone());
    spawn_erp(app.as_weak(), job, move |app, result| {
        with_desk_state(|state, desk| {
            if !request.finish(
                desk,
                app.get_current_screen(),
                active_frappe_doctype(state),
                &state.frappe_current_document,
            ) {
                return;
            }
            app.set_frappe_form_busy(false);
            app.set_comment_panel_attachment_progress("".into());
            let collaboration = &mut desk.write.state.collaboration;
            match result {
                Ok(Update::Uploaded(info)) => {
                    collaboration.status_message = format!("Attached {}", info.file_name);
                    collaboration
                        .attachments
                        .retain(|item| item.name != info.name);
                    collaboration.attachments.insert(0, info);
                    app.set_comment_panel_attach_path("".into());
                    sync_write_dialogs_to_ui(&app, desk);
                    start(&app, state, desk, Action::Refresh);
                }
                Ok(Update::Refreshed(items)) => {
                    collaboration.attachments = items;
                    sync_write_dialogs_to_ui(&app, desk);
                }
                Err(message) => show_alert(message, "red"),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Route {
        Route::Form {
            doctype: "Item".into(),
            name: name.into(),
        }
    }

    #[test]
    fn completion_for_another_route_document_or_session_is_dropped() {
        for stale in ["route", "document", "session", "reopened"] {
            let mut desk = super::super::tests::test_desk(item("ITEM-1"));
            let screen = desk.router.current().screen_id();
            let request = Request::begin(&mut desk, screen, "Item", "ITEM-1").unwrap();
            let mut active_name = "ITEM-1";
            match stale {
                "route" => {
                    desk.router.navigate(Route::List {
                        doctype: "Item".into(),
                    });
                }
                "document" => {
                    active_name = "ITEM-2";
                }
                "session" => {
                    desk.login_generation.bump();
                }
                "reopened" => {
                    desk.view_generation.bump();
                }
                _ => unreachable!(),
            }
            assert!(
                !request.finish(&mut desk, screen, "Item", active_name),
                "{stale}"
            );
            assert!(desk.pending_attachments.is_empty());
        }
    }

    #[test]
    fn duplicate_upload_is_rejected_even_after_reentering_the_document() {
        let mut desk = super::super::tests::test_desk(item("ITEM-1"));
        let screen = desk.router.current().screen_id();
        let original = Request::begin(&mut desk, screen, "Item", "ITEM-1").unwrap();
        desk.view_generation.bump();
        desk.form_draft.open();

        assert!(Request::begin(&mut desk, screen, "Item", "ITEM-1").is_err());
        assert!(!desk.form_draft.pending.get());
        assert!(!original.finish(&mut desk, screen, "Item", "ITEM-1"));
        let retry = Request::begin(&mut desk, screen, "Item", "ITEM-1").unwrap();
        assert!(retry.finish(&mut desk, screen, "Item", "ITEM-1"));
    }

    #[test]
    fn preparing_worker_jobs_performs_no_http() {
        use std::net::TcpListener;

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let client = ErpClient::from_session_sid(&url, "test-sid").unwrap();
        let local_file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        for action in [
            Action::Upload {
                path: local_file,
                is_private: true,
            },
            Action::Refresh,
        ] {
            // The callback prepares these jobs, then hands them to spawn_erp.
            // Drop them without executing to check that preparation is local.
            drop(action.worker_job(client.clone(), "Item".into(), "ITEM-1".into()));
        }
        assert_eq!(
            server.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
