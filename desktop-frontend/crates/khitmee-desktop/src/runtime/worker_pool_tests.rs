use super::{RouteGeneration, WorkerPool};
use khitmee_erp::ErpClient;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[path = "../frappe_core/slow_desk_test_support.rs"]
mod slow_desk;
use slow_desk::SlowDesk;

const LOAD_STEPS: usize = 4;
const REPORT_LATENCY: Duration = Duration::from_millis(1500);

fn reply(_route: &str) -> (&'static str, String) {
    ("application/json", "{\"message\": {}}".to_owned())
}

fn client(server: &SlowDesk) -> ErpClient {
    ErpClient::from_session_sid(&server.url, "fixture-sid").unwrap()
}

fn pool() -> Arc<WorkerPool> {
    WorkerPool::start(super::ERP_WORKERS)
}

fn submit_load(pool: &WorkerPool, generation: &RouteGeneration, job: impl FnOnce() + Send + 'static) {
    let token = generation.bump();
    let generation = generation.clone();
    pool.push(Box::new(move || {
        if generation.is_current(token) {
            job();
        }
    }), true);
}

fn submit_slow(pool: &WorkerPool, server: &SlowDesk, foreground: bool, done: Sender<()>) {
    let client = client(server);
    pool.push(Box::new(move || {
        let _ = client.get_method("frappe.desk.query_report.run", &[]);
        let _ = done.send(());
    }), foreground);
}

fn desk_load(client: &ErpClient, click: usize) {
    for step in 0..LOAD_STEPS {
        let _ = client.get_method("frappe.desk.load", &[("click", &click.to_string()), ("step", &step.to_string())]);
    }
}

struct Navigation {
    started: Duration,
    finished: Duration,
}

fn navigate(pool: &WorkerPool, server: &SlowDesk, generation: &RouteGeneration, click: usize) -> Navigation {
    let (sender, receiver) = channel();
    let client = client(server);
    let clicked = Instant::now();
    submit_load(pool, generation, move || {
        let started = clicked.elapsed();
        desk_load(&client, click);
        let _ = sender.send(Navigation { started, finished: clicked.elapsed() });
    });
    receiver.recv().unwrap()
}

fn contended_navigation(server: &SlowDesk, report: &SlowDesk, slow_foreground: usize) -> Navigation {
    let pool = pool();
    let (done, finished) = channel();
    for index in 0..2 {
        submit_slow(&pool, report, index < slow_foreground, done.clone());
    }
    thread::sleep(Duration::from_millis(20));
    let navigation = navigate(&pool, server, &RouteGeneration::default(), 0);
    for _ in 0..2 {
        finished.recv().unwrap();
    }
    navigation
}

struct Burst {
    last_finished: Duration,
    wasted_requests: usize,
    total_requests: usize,
}

fn click_burst(server: &SlowDesk, report: &SlowDesk) -> Burst {
    let pool = pool();
    let (done, finished) = channel();
    submit_slow(&pool, report, false, done.clone());
    thread::sleep(Duration::from_millis(20));
    let before = server.routes().len();
    let generation = RouteGeneration::default();
    let last = Arc::new(AtomicUsize::new(0));
    let (sender, receiver) = channel();
    let mut last_click = Instant::now();
    for click in 1..=5 {
        let client = client(server);
        let sender = sender.clone();
        last_click = Instant::now();
        let clicked = last_click;
        last.store(click, Ordering::SeqCst);
        submit_load(&pool, &generation, move || {
            desk_load(&client, click);
            let _ = sender.send((click, clicked.elapsed()));
        });
        thread::sleep(Duration::from_millis(40));
    }
    let _ = last_click;
    let last_finished = loop {
        let (click, elapsed) = receiver.recv().unwrap();
        if click == 5 {
            break elapsed;
        }
    };
    finished.recv().unwrap();
    thread::sleep(Duration::from_millis(50));
    let routes = server.routes()[before..].to_vec();
    let wasted_requests = routes.iter().filter(|route| !route.contains("click=5")).count();
    Burst { last_finished, wasted_requests, total_requests: routes.len() }
}

fn median(mut values: Vec<Duration>) -> u128 {
    values.sort();
    values[values.len() / 2].as_millis()
}

/// Same-machine before/after receipt for route loads competing with slow
/// reports and background jobs on the shared ERP worker pool.
/// `cargo test -p khitmee-desktop worker_pool_contention_receipt -- --ignored --nocapture`
#[test]
#[ignore]
fn worker_pool_contention_receipt() {
    let report = SlowDesk::new(REPORT_LATENCY, reply);
    for latency in [Duration::from_millis(25), Duration::from_millis(80)] {
        let server = SlowDesk::new(latency, reply);
        for (label, slow_foreground) in [("2 background jobs", 0), ("report + background", 1)] {
            let runs = (0..5).map(|_| contended_navigation(&server, &report, slow_foreground)).collect::<Vec<_>>();
            println!(
                "server latency {:>3} ms | {label:<18} | route start median {:>4} ms | route ready median {:>4} ms",
                latency.as_millis(),
                median(runs.iter().map(|run| run.started).collect()),
                median(runs.iter().map(|run| run.finished).collect()),
            );
        }
        let bursts = (0..5).map(|_| click_burst(&server, &report)).collect::<Vec<_>>();
        let mut wasted = bursts.iter().map(|burst| burst.wasted_requests).collect::<Vec<_>>();
        wasted.sort();
        println!(
            "server latency {:>3} ms | 5-click burst + 1 background job | last route ready median {:>4} ms | wasted requests median {} (total {})",
            latency.as_millis(),
            median(bursts.iter().map(|burst| burst.last_finished).collect()),
            wasted[2],
            bursts[0].total_requests,
        );
    }
}

#[test]
fn foreground_jobs_run_beside_busy_background_jobs_and_background_stays_capped() {
    let pool = pool();
    let running = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let (release, gate) = std::sync::mpsc::sync_channel::<()>(0);
    let gate = Arc::new(std::sync::Mutex::new(gate));
    let (finished, background_done) = channel();
    for _ in 0..3 {
        let (running, peak, gate, finished) = (running.clone(), peak.clone(), gate.clone(), finished.clone());
        pool.push(Box::new(move || {
            peak.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            gate.lock().unwrap().recv().unwrap();
            running.fetch_sub(1, Ordering::SeqCst);
            finished.send(()).unwrap();
        }), false);
    }
    thread::sleep(Duration::from_millis(50));
    let (foreground, foreground_done) = channel();
    for _ in 0..2 {
        let foreground = foreground.clone();
        pool.push(Box::new(move || foreground.send(()).unwrap()), true);
    }
    for _ in 0..2 {
        foreground_done.recv_timeout(Duration::from_secs(5)).expect("foreground job waited behind background work");
    }
    for _ in 0..3 {
        release.send(()).unwrap();
        background_done.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    assert_eq!(peak.load(Ordering::SeqCst), super::BACKGROUND_WORKERS);
}
