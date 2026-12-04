//! Opt-in route events emitted on the UI thread.
use std::cell::RefCell;
use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

struct Trace {
    file: File,
    origin: Instant,
    process_age_at_main: Duration,
    route: String,
    id: u64,
    first_frame: bool,
    data_applied: bool,
    data_frame: bool,
    software_frame: bool,
    all_frames: bool,
    first_presented: bool,
    shell_ready: bool,
    shell_frame: bool,
    home_widgets_pending: bool,
    home_widgets_frame: bool,
    input: Option<Input>,
}

#[derive(Clone, Copy)]
struct Input {
    started: Instant,
    glyph: char,
    edited: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    id: u64,
    first: bool,
    data: bool,
    shell: bool,
    home_widgets: bool,
    input: Option<Input>,
}

impl Trace {
    fn write(&mut self, event: &str, time: Instant) {
        self.write_at(event, self.elapsed_ms(time), None);
    }

    fn elapsed_ms(&self, time: Instant) -> f64 {
        (self.process_age_at_main + time.duration_since(self.origin)).as_secs_f64() * 1000.0
    }

    fn write_at(&mut self, event: &str, ms: f64, glyph: Option<char>) {
        let entry = serde_json::json!({
            "id": self.id,
            "route": self.route,
            "event": event,
            "ms": ms,
            "glyph": glyph,
        });
        if let Err(error) = writeln!(self.file, "{entry}") {
            eprintln!("Khitmee perf trace write failed: {error}");
        }
    }
}

/// Include loader time on Windows. After main starts, use only the monotonic clock.
pub(crate) fn process_age() -> Duration {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        use std::time::{SystemTime, UNIX_EPOCH};

        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } != 0 {
            let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            let unix_ticks = ticks.saturating_sub(116_444_736_000_000_000);
            if let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) {
                return now.saturating_sub(Duration::from_nanos(unix_ticks.saturating_mul(100)));
            }
        }
    }
    Duration::ZERO
}

pub(crate) fn install(window: &slint::Window, origin: Instant, process_age_at_main: Duration) -> std::io::Result<()> {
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
        let mut installed = Trace {
            file, origin, process_age_at_main, route: String::new(), id: 0,
            first_frame: false, data_applied: false, data_frame: false, software_frame,
            all_frames: std::env::var_os("KHITMEE_PERF_TRACE_FRAMES").is_some(),
            first_presented: false, shell_ready: false, shell_frame: false,
            home_widgets_pending: false, home_widgets_frame: false, input: None,
        };
        installed.write_at("process_start", 0.0, None);
        installed.write("main_entered", origin);
        *trace = Some(installed);
    });
    Ok(())
}

pub(crate) fn shell_ready() {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace.as_mut().filter(|trace| !trace.shell_ready) else { return };
        trace.shell_ready = true;
        trace.write("shell_ready", Instant::now());
    });
}

pub(crate) fn key_pressed(text: &str) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        let mut chars = text.chars();
        trace.input = match (chars.next(), chars.next()) {
            (Some(glyph), None) if !glyph.is_control() => Some(Input {
                started: Instant::now(), glyph, edited: false,
            }),
            _ => None,
        };
    });
}

pub(crate) fn input_edited(query: &str) {
    TRACE.with_borrow_mut(|trace| {
        let Some(input) = trace.as_mut().and_then(|trace| trace.input.as_mut()) else { return };
        input.edited = query.ends_with(input.glyph);
    });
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
        trace.home_widgets_pending = false;
        trace.home_widgets_frame = false;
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

pub(crate) fn home_widgets_applied(window: &slint::Window) {
    TRACE.with_borrow_mut(|trace| {
        let Some(trace) = trace else { return };
        if trace.id == 0 || trace.home_widgets_frame || trace.home_widgets_pending {
            return;
        }
        trace.home_widgets_pending = true;
        trace.write("home_widgets_applied", Instant::now());
        window.request_redraw();
    });
}

fn pending_frame() -> Option<Frame> {
    TRACE.with_borrow(|trace| {
        let trace = trace.as_ref()?;
        let first = trace.id != 0 && !trace.first_frame;
        let data = trace.data_applied && !trace.data_frame;
        let shell = trace.shell_ready && !trace.shell_frame;
        let home_widgets = trace.home_widgets_pending;
        let input = trace.input.filter(|input| input.edited);
        (trace.all_frames || first || data || shell || home_widgets || input.is_some() || !trace.first_presented)
            .then_some(Frame { id: trace.id, first, data, shell, home_widgets, input })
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
        let Some(trace) = trace else { return };
        if trace.all_frames {
            trace.write("frame_presented", time);
        }
        if !trace.first_presented {
            trace.first_presented = true;
            trace.write("first_presented", time);
        }
        if frame.shell && !trace.shell_frame {
            trace.shell_frame = true;
            trace.write("shell_frame", time);
        }
        if let Some(input) = frame.input {
            if trace.input.is_some_and(|current| current.started == input.started) {
                trace.input = None;
                trace.write_at("key_pressed", trace.elapsed_ms(input.started), Some(input.glyph));
                trace.write_at("input_frame", trace.elapsed_ms(time), Some(input.glyph));
            }
        }
        if trace.id != frame.id { return; }
        if frame.first && !trace.first_frame {
            trace.first_frame = true;
            trace.write("first_frame", time);
        }
        if frame.data && !trace.data_frame {
            trace.data_frame = true;
            trace.write("data_frame", time);
        }
        if frame.home_widgets && !trace.home_widgets_frame {
            trace.home_widgets_pending = false;
            trace.home_widgets_frame = true;
            trace.write("home_widgets_frame", time);
        }
    });
}
