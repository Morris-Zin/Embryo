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
use std::any::Any;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;

type ErasedJob = Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>;
type ErasedTask = Box<dyn FnOnce() + Send>;

struct WorkerPool {
    sender: mpsc::Sender<ErasedTask>,
}

impl WorkerPool {
    fn new() -> Self {
        let (sender, receiver) = mpsc::channel::<ErasedTask>();
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..2 {
            let worker_receiver = Arc::clone(&receiver);
            thread::spawn(move || loop {
                let job = match worker_receiver.lock() {
                    Ok(guard) => guard.recv(),
                    Err(_) => return,
                };
                match job {
                    Ok(job) => job(),
                    Err(_) => return,
                }
            });
        }
        Self { sender }
    }

    fn spawn(job: ErasedTask) {
        if Self::global().sender.send(job).is_err() {
            // The pool is static and lives for the process lifetime; a send
            // failure can only occur during thread teardown and means the
            // result is no longer useful.
        }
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
    let erased_job: ErasedJob = Box::new(move || Box::new(job()) as Box<dyn Any + Send>);
    WorkerPool::spawn(Box::new(move || {
        let result = erased_job();
        let _ = weak.upgrade_in_event_loop(move |app| {
            if let Ok(result) = result.downcast::<T>() {
                on_done(app, *result);
            }
        });
    }));
}

/// Monotonic route/load generation used to drop stale worker replies.
#[derive(Clone, Debug, Default)]
pub struct RouteGeneration {
    current: Arc<AtomicU64>,
}

impl RouteGeneration {
    /// Starts a new route/load generation and returns its token.
    pub fn bump(&self) -> u64 {
        self.current.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    /// Returns true when `token` is still the latest generation.
    pub fn is_current(&self, token: u64) -> bool {
        self.current.load(Ordering::SeqCst) == token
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
