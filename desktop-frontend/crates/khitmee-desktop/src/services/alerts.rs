use crate::{AppWindow, DeskAlertRow, Theme};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel, Weak};
use std::cell::RefCell;
use std::time::Duration;

const ALERT_DURATION: Duration = Duration::from_secs(7);

#[derive(Default)]
struct AlertQueue {
    next_id: i32,
    entries: Vec<Alert>,
}

struct Alert {
    row: DeskAlertRow,
    revision: u64,
}

impl AlertQueue {
    fn push(&mut self, text: SharedString, indicator: &str) -> i32 {
        self.next_id = self.next_id.checked_add(1).expect("alert id exhausted");
        self.entries.push(Alert {
            row: DeskAlertRow {
                id: self.next_id,
                kind: match indicator.to_ascii_lowercase().as_str() {
                    "green" => "success",
                    "red" => "error",
                    "orange" | "yellow" => "warning",
                    _ => "info",
                }
                .into(),
                text,
            },
            revision: 0,
        });
        self.next_id
    }

    fn dismiss(&mut self, id: i32) -> bool {
        let Some(index) = self.entries.iter().position(|entry| entry.row.id == id) else {
            return false;
        };
        self.entries.remove(index);
        true
    }

    fn reset_expiration(&mut self, id: i32) -> Option<u64> {
        let entry = self.entries.iter_mut().find(|entry| entry.row.id == id)?;
        entry.revision += 1;
        Some(entry.revision)
    }

    fn expire(&mut self, id: i32, revision: u64) -> bool {
        let current = self
            .entries
            .iter()
            .any(|entry| entry.row.id == id && entry.revision == revision);
        current && self.dismiss(id)
    }
}

#[derive(Default)]
struct AlertHost {
    app: Weak<AppWindow>,
    queue: AlertQueue,
}

thread_local! {
    static HOST: RefCell<AlertHost> = RefCell::new(AlertHost::default());
}

/// Installs the alert service for this window on the Slint event loop.
pub fn install(app: &AppWindow) {
    HOST.with_borrow_mut(|host| {
        host.app = app.as_weak();
        host.queue.entries.clear();
    });
    let theme = app.global::<Theme>();
    theme.set_desk_alerts(ModelRc::default());
    theme.on_dismiss_desk_alert(|id| update(|queue| queue.dismiss(id)));
    theme.on_pause_desk_alert(|id, paused| {
        if let Some(revision) = HOST.with_borrow_mut(|host| host.queue.reset_expiration(id)) {
            if !paused {
                schedule_expiration(id, revision);
            }
        }
    });
}

/// Shows a seven-second Desk alert. Call from the Slint event-loop thread.
pub fn show_alert(message: impl Into<SharedString>, indicator: &str) {
    let mut id = None;
    update(|queue| {
        id = Some(queue.push(message.into(), indicator));
        true
    });
    if let Some(id) = id {
        schedule_expiration(id, 0);
    }
}

fn schedule_expiration(id: i32, revision: u64) {
    Timer::single_shot(ALERT_DURATION, move || {
        update(|queue| queue.expire(id, revision));
    });
}

fn update(change: impl FnOnce(&mut AlertQueue) -> bool) {
    let snapshot = HOST.with_borrow_mut(|host| {
        let app = host.app.upgrade()?;
        change(&mut host.queue).then(|| {
            let rows: Vec<_> = host
                .queue
                .entries
                .iter()
                .map(|entry| entry.row.clone())
                .collect();
            (app, rows)
        })
    });
    if let Some((app, rows)) = snapshot {
        app.global::<Theme>()
            .set_desk_alerts(ModelRc::new(VecModel::from(rows)));
    }
}

#[cfg(test)]
mod tests {
    use super::AlertQueue;

    #[test]
    fn stack_retains_duplicate_messages_and_expires_by_id() {
        let mut queue = AlertQueue::default();
        let saved = queue.push("Saved".into(), "green");
        let duplicate = queue.push("Saved".into(), "green");
        let error = queue.push("Could not save".into(), "red");
        assert!(queue.expire(duplicate, 0));
        assert_eq!(
            queue
                .entries
                .iter()
                .map(|entry| entry.row.id)
                .collect::<Vec<_>>(),
            [saved, error]
        );
        assert_eq!(queue.entries[0].row.kind, "success");
        assert_eq!(queue.entries[1].row.kind, "error");
    }

    #[test]
    fn pause_invalidates_old_expiration_and_dismiss_is_idempotent() {
        let mut queue = AlertQueue::default();
        let id = queue.push("Warning".into(), "orange");
        queue.reset_expiration(id).unwrap();
        assert!(!queue.expire(id, 0));
        let resumed = queue.reset_expiration(id).unwrap();
        assert!(!queue.expire(id, resumed - 1));
        assert!(queue.expire(id, resumed));
        assert!(!queue.dismiss(id));
    }
}
