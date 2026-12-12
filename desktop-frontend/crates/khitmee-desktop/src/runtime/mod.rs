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
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

pub(crate) mod perf_trace;

#[path = "../services/mod.rs"]
pub mod services;

type ErasedTask = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Queues {
    foreground: VecDeque<ErasedTask>,
    background: VecDeque<ErasedTask>,
    running_background: usize,
}

const ERP_WORKERS: usize = 4;
const BACKGROUND_WORKERS: usize = 1;

#[derive(Default)]
struct WorkerPool {
    queues: Mutex<Queues>,
    ready: Condvar,
}

impl WorkerPool {
    fn global() -> &'static Arc<Self> {
        static POOL: OnceLock<Arc<WorkerPool>> = OnceLock::new();
        POOL.get_or_init(|| Self::start(ERP_WORKERS))
    }

    fn start(workers: usize) -> Arc<Self> {
        let pool = Arc::new(WorkerPool::default());
        for _ in 0..workers {
            let pool = pool.clone();
            thread::spawn(move || loop {
                let queues = pool.queues.lock().expect("ERP worker queue lock");
                let mut queues = pool.ready.wait_while(queues, |queues| {
                    queues.foreground.is_empty()
                        && (queues.background.is_empty() || queues.running_background >= BACKGROUND_WORKERS)
                }).expect("ERP worker queue lock");
                let (job, background) = match queues.foreground.pop_front() {
                    Some(job) => (job, false),
                    None => (queues.background.pop_front().expect("ERP worker was woken for a queued job"), true),
                };
                queues.running_background += usize::from(background);
                drop(queues);
                job();
                if background {
                    pool.queues.lock().expect("ERP worker queue lock").running_background -= 1;
                    pool.ready.notify_all();
                }
            });
        }
        pool
    }

    fn enqueue(job: ErasedTask, foreground: bool) {
        Self::global().push(job, foreground);
    }

    fn push(&self, job: ErasedTask, foreground: bool) {
        let mut queues = self.queues.lock().expect("ERP worker queue lock");
        if foreground {
            queues.foreground.push_back(job);
        } else {
            queues.background.push_back(job);
        }
        self.ready.notify_one();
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
    WorkerPool::enqueue(Box::new(move || {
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
    }), foreground);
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
#[path = "worker_pool_tests.rs"]
mod worker_pool_tests;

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
