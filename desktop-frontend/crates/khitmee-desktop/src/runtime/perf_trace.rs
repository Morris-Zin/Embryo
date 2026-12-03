//! Opt-in route events emitted on the UI thread.
use std::cell::RefCell;
use std::fs::File;
use std::io::Write;
use std::time::Instant;

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

struct Trace {
    file: File,
    origin: Instant,
    route: String,
    id: u64,
    first_frame: bool,
    data_applied: bool,
    data_frame: bool,
    software_frame: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    id: u64,
    first: bool,
    data: bool,
}

impl Trace {
    fn write(&mut self, event: &str, time: Instant) {
        let entry = serde_json::json!({
            "id": self.id,
            "route": self.route,
            "event": event,
            "ms": time.duration_since(self.origin).as_secs_f64() * 1000.0,
        });
        if let Err(error) = writeln!(self.file, "{entry}") {
            eprintln!("Khitmee perf trace write failed: {error}");
        }
    }
}

pub(crate) fn install(window: &slint::Window) -> std::io::Result<()> {
    let Some(path) = std::env::var_os("KHITMEE_PERF_TRACE") else {
        return Ok(());
    };
    let file = File::create(path)?;
    let software_frame = match window.set_rendering_notifier(|state, _| {
        if matches!(state, slint::RenderingState::AfterRendering) {
            if let Some(frame) = pending_frame() {
                frame_rendered(frame);
            }
        }
    }) {
        Ok(()) => false,
        Err(slint::SetRenderingNotifierError::Unsupported) => true,
        Err(error) => return Err(std::io::Error::other(error.to_string())),
    };
    TRACE.with_borrow_mut(|trace| {
        *trace = Some(Trace {
            file, origin: Instant::now(), route: String::new(), id: 0,
            first_frame: false, data_applied: false, data_frame: false, software_frame,
        });
    });
    Ok(())
}

pub(crate) fn start(route: &str) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        if route.is_empty() || trace.route == route {
            return;
        }
        trace.route = route.to_owned();
        trace.id += 1;
        trace.first_frame = false;
        trace.data_applied = false;
        trace.data_frame = false;
        trace.write("start", Instant::now());
    });
}

pub(crate) fn data_applied(window: &slint::Window) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        if trace.id == 0 || trace.data_applied {
            return;
        }
        trace.data_applied = true;
        trace.write("data_applied", Instant::now());
        window.request_redraw();
    });
}

fn pending_frame() -> Option<Frame> {
    TRACE.with_borrow(|trace| {
        let trace = trace.as_ref()?;
        let first = trace.id != 0 && !trace.first_frame;
        let data = trace.data_applied && !trace.data_frame;
        (first || data).then_some(Frame { id: trace.id, first, data })
    })
}

pub(crate) fn software_redraw() {
    // Slint's software backend has no rendering notifier. The winit window
    // filter runs just before its synchronous RedrawRequested handler. Queue
    // a completion for that frame, carrying its route ID and data state.
    if TRACE.with_borrow(|trace| trace.as_ref().is_some_and(|trace| trace.software_frame)) {
        if let Some(frame) = pending_frame() {
            let _ = slint::invoke_from_event_loop(move || frame_rendered(frame));
        }
    }
}

fn frame_rendered(frame: Frame) {
    let time = Instant::now();
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace.as_mut().filter(|trace| trace.id == frame.id) else { return };
        if frame.first && !trace.first_frame {
            trace.first_frame = true;
            trace.write("first_frame", time);
        }
        if frame.data && !trace.data_frame {
            trace.data_frame = true;
            trace.write("data_frame", time);
        }
    });
}
