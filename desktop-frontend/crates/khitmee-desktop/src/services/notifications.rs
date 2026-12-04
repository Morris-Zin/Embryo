use crate::frappe_core::frappe_relative_time;
use crate::frappe_report::format::strip_html_tags;
use crate::runtime::{spawn_erp, spawn_erp_background};
use crate::{AppWindow, DeskNotificationRow, Theme};
use khitmee_erp::{ErpClient, ErpError, ErpResult};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(60);
const LOG_METHOD: &str = "frappe.desk.doctype.notification_log.notification_log";

#[derive(Clone)]
struct Session {
    window: Weak<AppWindow>,
    client: ErpClient,
    user: String,
    timezone_offset: i64,
}

#[derive(Default)]
struct NotificationService {
    session: Option<Session>,
    timer: Timer,
    generation: u64,
    running: bool,
    queued_writes: VecDeque<Operation>,
    latest: Option<Snapshot>,
}

#[derive(PartialEq)]
struct Snapshot {
    unread: i32,
    rows: Vec<DeskNotificationRow>,
}

enum Operation {
    Refresh,
    MarkRead(String),
    MarkAllRead,
}

thread_local! {
    static SERVICE: RefCell<NotificationService> = RefCell::new(NotificationService::default());
}

/// Starts one Notification Log service for the authenticated UI session.
/// The active session's identity and timestamp offset come from Desk boot.
pub fn start(app: &AppWindow, client: ErpClient, user: String, timezone_offset: i64) {
    stop(app);
    SERVICE.with_borrow_mut(|service| {
        service.session = Some(Session {
            window: app.as_weak(),
            client,
            user,
            timezone_offset,
        });
    });
    let theme = app.global::<Theme>();
    theme.on_refresh_desk_notifications(refresh);
    theme.on_mark_desk_notifications_read(mark_all_read);
    theme.on_mark_desk_notification_read(|id| mark_read(id.to_string()));
    refresh();
}

pub fn is_active() -> bool {
    SERVICE.with_borrow(|service| service.session.is_some())
}

/// Cancels the pending poll and ignores completions for a signed-out session.
pub fn stop(app: &AppWindow) {
    SERVICE.with_borrow_mut(|service| {
        service.timer.stop();
        service.generation += 1;
        service.session = None;
        service.running = false;
        service.queued_writes.clear();
        service.latest = None;
    });
    let theme = app.global::<Theme>();
    theme.set_desk_notification_unread(0);
    theme.set_desk_notification_rows(ModelRc::default());
    theme.set_desk_notifications_open(false);
    theme.set_desk_notifications_loading(false);
    theme.set_desk_notifications_error(false);
}

pub fn refresh() {
    enqueue(Operation::Refresh);
}

pub fn mark_all_read() {
    enqueue(Operation::MarkAllRead);
}

pub fn mark_read(docname: String) {
    if !docname.is_empty() {
        enqueue(Operation::MarkRead(docname));
    }
}

fn enqueue(operation: Operation) {
    let request = SERVICE.with_borrow_mut(|service| {
        let session = service.session.clone()?;
        if service.running {
            if !matches!(operation, Operation::Refresh) {
                service.queued_writes.push_back(operation);
            }
            return None;
        }
        service.timer.stop();
        service.running = true;
        Some((
            session,
            service.generation,
            operation,
            service.latest.is_none(),
        ))
    });
    if let Some((session, generation, operation, first_load)) = request {
        let weak = session.window.clone();
        if first_load {
            if let Some(app) = weak.upgrade() {
                app.global::<Theme>().set_desk_notifications_loading(true);
            }
        }
        let write = !matches!(operation, Operation::Refresh);
        let job = move || fetch_snapshot(session, operation).map_err(|err| err.to_string());
        let completion = move |app, result| finish(app, generation, write, result);
        if write {
            spawn_erp(weak, job, completion);
        } else {
            spawn_erp_background(weak, job, completion);
        }
    }
}

fn finish(app: AppWindow, generation: u64, write: bool, result: Result<Snapshot, String>) {
    let Some((snapshot, next, unavailable)) = SERVICE.with_borrow_mut(|service| {
        if service.generation != generation {
            return None;
        }
        service.running = false;
        let snapshot = result
            .as_ref()
            .ok()
            .filter(|current| service.latest.as_ref() != Some(current));
        let update = snapshot.map(|current| {
            let rows = current.rows.clone();
            service.latest = Some(Snapshot {
                unread: current.unread,
                rows: rows.clone(),
            });
            (current.unread, rows)
        });
        let next = service.queued_writes.pop_front();
        if next.is_none() {
            service
                .timer
                .start(TimerMode::SingleShot, POLL_INTERVAL, refresh);
        }
        Some((update, next, service.latest.is_none()))
    }) else {
        return;
    };
    let theme = app.global::<Theme>();
    theme.set_desk_notifications_loading(false);
    theme.set_desk_notifications_error(unavailable);
    if let Some((unread, rows)) = snapshot {
        theme.set_desk_notification_unread(unread);
        theme.set_desk_notification_rows(ModelRc::new(VecModel::from(rows)));
    }
    if write && result.is_err() {
        super::alerts::show_alert("Could not update notifications", "red");
    }
    if let Some(next) = next {
        enqueue(next);
    }
}

fn fetch_snapshot(session: Session, operation: Operation) -> ErpResult<Snapshot> {
    let client = &session.client;
    match operation {
        Operation::Refresh => {}
        Operation::MarkRead(docname) => {
            client.post_method(
                &format!("{LOG_METHOD}.mark_as_read"),
                &json!({ "docname": docname }),
            )?;
        }
        Operation::MarkAllRead => {
            client.post_method(&format!("{LOG_METHOD}.mark_all_as_read"), &json!({}))?;
        }
    }
    let payload = client.get_method(
        &format!("{LOG_METHOD}.get_notification_logs"),
        &[("limit", "20")],
    )?;
    let logs = payload["notification_logs"]
        .as_array()
        .ok_or_else(|| ErpError("Invalid Notification Log response".to_owned()))?;
    let unread = client
        .document_count_raw(
            "Notification Log",
            json!({
                "read": 0, "for_user": session.user,
            }),
        )?
        .clamp(0, i32::MAX as i64) as i32;
    let rows = logs
        .iter()
        .filter_map(|row| notification_row(row, session.timezone_offset))
        .collect();
    Ok(Snapshot { unread, rows })
}

fn notification_row(row: &Value, timezone_offset: i64) -> Option<DeskNotificationRow> {
    let name = row["name"].as_str().filter(|name| !name.is_empty())?;
    let field = |key: &str| row[key].as_str().filter(|value| !value.trim().is_empty());
    let title = field("title")
        .or_else(|| field("subject"))
        .unwrap_or_default();
    let unread = !matches!(row["read"], Value::Bool(true))
        && row["read"].as_i64().unwrap_or_default() != 1
        && row["read"].as_str() != Some("1");
    let sender = field("from_user")
        .and_then(|user| user.chars().next())
        .map(|initial| initial.to_uppercase().collect::<String>())
        .unwrap_or_default();
    let link = field("link")
        .filter(|url| {
            (url.starts_with('/') && !url.starts_with("//"))
                || url.starts_with("https://")
                || url.starts_with("http://")
        })
        .unwrap_or_default();
    Some(DeskNotificationRow {
        id: name.into(),
        title: strip_html_tags(title).into(),
        timestamp: frappe_relative_time(row.get("creation"), timezone_offset).into(),
        unread,
        sender: sender.into(),
        doctype: field("document_type").unwrap_or("Notification Log").into(),
        docname: field("document_name").unwrap_or(name).into(),
        link: link.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_uses_current_and_legacy_fields_and_safe_route_fallback() {
        let current = notification_row(
            &json!({
                "name": "notif-1", "title": "<b>Assigned</b>", "read": 0, "from_user": "admin",
                "document_type": "Task", "document_name": "TASK-1", "link": "/desk/task/TASK-1"
            }),
            0,
        )
        .unwrap();
        assert_eq!(current.title, "Assigned");
        assert_eq!(current.sender, "A");
        assert_eq!(current.doctype, "Task");
        assert_eq!(current.link, "/desk/task/TASK-1");
        assert!(current.unread);
        let legacy = notification_row(
            &json!({
                "name": "notif-2", "subject": "Legacy", "read": 1, "link": "javascript:alert(1)"
            }),
            0,
        )
        .unwrap();
        assert_eq!(legacy.title, "Legacy");
        assert_eq!(legacy.doctype, "Notification Log");
        assert_eq!(legacy.docname, "notif-2");
        assert!(legacy.link.is_empty());
        assert!(!legacy.unread);
    }
}
