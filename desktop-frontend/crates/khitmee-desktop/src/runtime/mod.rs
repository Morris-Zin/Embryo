//! Small worker-pool bridge for blocking ERP work.
//!
//! ERPNext calls use `reqwest::blocking`, so screens must not run them on the
//! Slint event-loop thread. New screens should follow this pattern: clone the
//! `ErpClient`, bump the screen's [`RouteGeneration`], pass the token with the
//! job into [`spawn_erp`], and ignore the result in `on_done` when the token is
//! no longer current. The window can then render immediately while card values,
//! counts, and other ERP-backed fields fill in when the worker reply arrives.

use crate::AppWindow;
use slint::Weak;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread;

#[path = "../services/mod.rs"]
pub mod services;

type ErasedTask = Box<dyn FnOnce() + Send>;

struct WorkerPool {
    senders: Vec<mpsc::Sender<ErasedTask>>,
    next: AtomicUsize,
}

impl WorkerPool {
    fn new() -> Self {
        let mut senders = Vec::new();
        for _ in 0..2 {
            let (sender, receiver) = mpsc::channel::<ErasedTask>();
            senders.push(sender);
            thread::spawn(move || {
                while let Ok(job) = receiver.recv() {
                    job();
                }
            });
        }
        Self {
            senders,
            next: AtomicUsize::new(0),
        }
    }

    fn spawn(job: ErasedTask) -> bool {
        let pool = Self::global();
        let index = pool.next.fetch_add(1, Ordering::Relaxed) % pool.senders.len();
        pool.senders[index].send(job).is_ok()
    }

    fn global() -> &'static Self {
        static POOL: OnceLock<WorkerPool> = OnceLock::new();
        POOL.get_or_init(WorkerPool::new)
    }
}

/// Runs one blocking ERP job on the shared worker pool and delivers its result
/// to the Slint event loop if the window still exists.
pub fn spawn_erp<T: Send + 'static>(
    weak: Weak<AppWindow>,
    job: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(AppWindow, T) + Send + 'static,
) {
    spawn_erp_job(weak, job, on_done, true);
}

/// Runs background maintenance without changing the foreground progress bar.
pub fn spawn_erp_background<T: Send + 'static>(
    weak: Weak<AppWindow>,
    job: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(AppWindow, T) + Send + 'static,
) {
    spawn_erp_job(weak, job, on_done, false);
}

fn spawn_erp_job<T: Send + 'static>(
    weak: Weak<AppWindow>,
    job: impl FnOnce() -> T + Send + 'static,
    on_done: impl FnOnce(AppWindow, T) + Send + 'static,
    foreground: bool,
) {
    let window = foreground.then(|| weak.upgrade()).flatten();
    if let Some(app) = &window {
        services::progress::start(app);
    }
    let tracked = window.is_some();
    let accepted = WorkerPool::spawn(Box::new(move || {
        // In unwind builds, release the progress slot and keep the worker alive
        // if the job panics. Rust's panic hook still reports the panic.
        let result = catch_unwind(AssertUnwindSafe(job));
        let _ = weak.upgrade_in_event_loop(move |app| {
            if tracked {
                services::progress::finish(&app);
            }
            if let Ok(value) = result {
                on_done(app, value);
            }
        });
    }));
    if !accepted {
        if let Some(app) = &window {
            services::progress::finish(app);
        }
    }
}

/// Monotonic route/load generation used to drop stale worker replies.
#[derive(Clone, Debug, Default)]
pub struct RouteGeneration {
    current: Arc<AtomicU64>,
}

impl RouteGeneration {
    pub(crate) fn current(&self) -> u64 {
        self.current.load(Ordering::SeqCst)
    }

    /// Starts a new route/load generation and returns its token.
    pub fn bump(&self) -> u64 {
        self.current.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    /// Returns true when `token` is still the latest generation.
    pub fn is_current(&self, token: u64) -> bool {
        self.current() == token
    }
}

#[cfg(test)]
mod tests {
    use super::RouteGeneration;

    #[test]
    fn route_generation_bump_returns_monotonic_tokens() {
        let generation = RouteGeneration::default();
        let first = generation.bump();
        let second = generation.bump();
        assert!(second > first);
    }

    #[test]
    fn route_generation_accepts_latest_token() {
        let generation = RouteGeneration::default();
        let token = generation.bump();
        assert!(generation.is_current(token));
    }

    #[test]
    fn route_generation_rejects_stale_token_after_bump() {
        let generation = RouteGeneration::default();
        let stale = generation.bump();
        generation.bump();
        assert!(!generation.is_current(stale));
    }

    #[test]
    fn route_generation_clones_share_state() {
        let generation = RouteGeneration::default();
        let clone = generation.clone();
        let token = generation.bump();
        assert!(clone.is_current(token));
        clone.bump();
        assert!(!generation.is_current(token));
    }
}
