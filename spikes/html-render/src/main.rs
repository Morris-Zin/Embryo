//! Spike: render ERPNext HTML islands natively and show them as a Slint Image.
//!
//! usage: html-render-spike <baseline|blitz|litehtml|litehtml-stock> <html> <width>
//!        [--out png] [--repeat N] [--height H] [--retain] [--ui-ms MS]
//!        [--snapshot png] [--assets dir] [--print-media]

#[cfg(feature = "blitz")]
mod blitz_engine;
#[cfg(feature = "litehtml")]
mod lh_engine;
#[cfg(feature = "litehtml")]
mod lh_pixbuf;
mod mem;
#[cfg(any(feature = "blitz", feature = "litehtml"))]
mod resources;

use std::{any::Any, path::PathBuf, time::Instant};

pub const VIEWPORT_HEIGHT: u32 = 900;
pub const MAX_HEIGHT: u32 = 16_000;

/// Premultiplied RGBA frame plus whatever the engine keeps alive for re-use.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub parse_ms: f64,
    pub layout_ms: f64,
    pub paint_ms: f64,
    pub retained: Option<Box<dyn Any>>,
}

pub struct Job {
    pub html: String,
    pub width: u32,
    pub height: u32,
    pub assets: PathBuf,
    #[cfg(any(feature = "blitz", feature = "litehtml"))]
    pub print_media: bool,
}

trait Engine {
    fn render(&mut self, job: &Job) -> Frame;
}

struct Baseline;
impl Engine for Baseline {
    fn render(&mut self, job: &Job) -> Frame {
        Frame {
            width: job.width,
            height: job.height,
            rgba: vec![255; (job.width * job.height * 4) as usize],
            parse_ms: 0.0,
            layout_ms: 0.0,
            paint_ms: 0.0,
            retained: None,
        }
    }
}

fn engine(name: &str) -> Box<dyn Engine> {
    match name {
        "baseline" => Box::new(Baseline),
        #[cfg(feature = "blitz")]
        "blitz" => Box::new(blitz_engine::Blitz::default()),
        #[cfg(feature = "litehtml")]
        "litehtml" => Box::new(lh_engine::LiteHtml::patched()),
        #[cfg(feature = "litehtml")]
        "litehtml-stock" => Box::new(lh_engine::LiteHtml::stock()),
        other => panic!("engine {other} is not compiled into this build"),
    }
}

slint::slint! {
    #[edition = "1.19"]
    import { ScrollView } from "std-widgets.slint";
    export component Viewer inherits Window {
        in property <image> page;
        title: "html-render spike";
        preferred-width: 1000px;
        preferred-height: 800px;
        ScrollView {
            content-width: root.page.width * 1px;
            content-height: root.page.height * 1px;
            Image { x: 0; y: 0; width: root.page.width * 1px; height: root.page.height * 1px; source: root.page; }
        }
    }
}

fn save_png(path: &str, width: u32, height: u32, rgba: &[u8]) {
    let file = std::io::BufWriter::new(std::fs::File::create(path).expect("create png"));
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .expect("write png");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let name = args[0].clone();
    let html = std::fs::read_to_string(&args[1]).expect("read html");
    let job = Job {
        html,
        width: args[2].parse().expect("width"),
        height: opt("--height").map_or(VIEWPORT_HEIGHT, |v| v.parse().unwrap()),
        assets: opt("--assets").map(PathBuf::from).unwrap_or_default(),
        #[cfg(any(feature = "blitz", feature = "litehtml"))]
        print_media: args.iter().any(|a| a == "--print-media"),
    };
    let repeat: usize = opt("--repeat").map_or(1, |v| v.parse().unwrap());
    let retain = args.iter().any(|a| a == "--retain");
    let ui_ms: u64 = opt("--ui-ms").map_or(0, |v| v.parse().unwrap());
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }

    let start = mem::sample();
    let mut engine = engine(&name);
    let mut totals = Vec::new();
    let mut frame = None;
    let mut first = (0.0, 0.0, 0.0);
    for i in 0..repeat.max(1) {
        drop(frame.take());
        let t = Instant::now();
        let f = engine.render(&job);
        totals.push(t.elapsed().as_secs_f64() * 1000.0);
        if i == 0 {
            first = (f.parse_ms, f.layout_ms, f.paint_ms);
        }
        frame = Some(f);
    }
    let mut frame = frame.unwrap();
    let after_render = mem::sample();

    if let Some(out) = opt("--out") {
        save_png(&out, frame.width, frame.height, &frame.rgba);
    }

    let mut warm: Vec<f64> = totals.iter().skip(1).copied().collect();
    warm.sort_by(|a, b| a.total_cmp(b));
    let warm_median = warm.get(warm.len() / 2).copied();

    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(frame.width, frame.height);
    buffer.make_mut_bytes().copy_from_slice(&frame.rgba);
    frame.rgba = Vec::new();
    let retained = frame.retained.take();
    let (engine_kept, retained_kept) = if retain {
        (Some(engine), retained)
    } else {
        drop(retained);
        drop(engine);
        (None, None)
    };

    let mut idle = None;
    if ui_ms > 0 {
        let viewer = Viewer::new().expect("window");
        // Pages are painted over an opaque white base, so premultiplied == straight.
        viewer.set_page(slint::Image::from_rgba8(buffer));
        let result = std::rc::Rc::new(std::cell::RefCell::new(None));
        let out = result.clone();
        let weak = viewer.as_weak();
        let snapshot = opt("--snapshot");
        // Let the window settle, then measure idle CPU over the remaining time.
        let settle = std::time::Duration::from_millis(ui_ms / 2);
        let window = std::time::Duration::from_millis(ui_ms / 2);
        let t0 = slint::Timer::default();
        let t1 = std::rc::Rc::new(slint::Timer::default());
        let t1c = t1.clone();
        t0.start(slint::TimerMode::SingleShot, settle, move || {
            let begin = mem::sample();
            let out = out.clone();
            let weak = weak.clone();
            let snapshot = snapshot.clone();
            t1c.start(slint::TimerMode::SingleShot, window, move || {
                let end = mem::sample();
                *out.borrow_mut() = Some((end, (end.cpu_ms - begin.cpu_ms) / window.as_secs_f64()));
                if let (Some(path), Some(v)) = (snapshot.as_ref(), weak.upgrade()) {
                    match v.window().take_snapshot() {
                        Ok(s) => save_png(path, s.width(), s.height(), s.as_bytes()),
                        Err(e) => eprintln!("snapshot failed: {e}"),
                    }
                }
                let _ = slint::quit_event_loop();
            });
        });
        viewer.run().expect("run");
        idle = result.borrow_mut().take();
    }
    drop(retained_kept);
    drop(engine_kept);

    let idle_json = idle.map_or("null".to_owned(), |(s, cpu_ms_per_s)| {
        format!(
            "{{\"private_mib\":{:.2},\"private_ws_mib\":{:.2},\"ws_mib\":{:.2},\"idle_cpu_pct_one_core\":{:.3}}}",
            s.private_mib,
            s.private_ws_mib,
            s.ws_mib,
            cpu_ms_per_s / 10.0
        )
    });
    println!(
        "{{\"engine\":\"{name}\",\"width\":{},\"height\":{},\"cold_ms\":{:.1},\"cold_parse_ms\":{:.1},\"cold_layout_ms\":{:.1},\"cold_paint_ms\":{:.1},\"warm_median_ms\":{},\"warm_parse_ms\":{:.1},\"warm_layout_ms\":{:.1},\"warm_paint_ms\":{:.1},\"retain\":{retain},\"start_private_mib\":{:.2},\"after_render_private_mib\":{:.2},\"after_render_private_ws_mib\":{:.2},\"peak_private_mib\":{:.2},\"ui_idle\":{idle_json}}}",
        frame.width,
        frame.height,
        totals[0],
        first.0,
        first.1,
        first.2,
        warm_median.map_or("null".to_owned(), |v| format!("{v:.1}")),
        frame.parse_ms,
        frame.layout_ms,
        frame.paint_ms,
        start.private_mib,
        after_render.private_mib,
        after_render.private_ws_mib,
        mem::sample().peak_private_mib,
    );
}
