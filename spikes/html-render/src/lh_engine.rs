use std::time::Instant;

use litehtml::{pixbuf::PixbufContainer as Stock, Document, DocumentContainer, DrawContext, MediaType, Position};

use crate::{lh_pixbuf::PixbufContainer as Patched, resources, Engine, Frame, Job, MAX_HEIGHT};

/// What both pixel containers offer beyond litehtml's callback trait.
trait Pixels: DocumentContainer {
    fn pending(&mut self) -> Vec<(String, bool)>;
    fn image(&mut self, url: &str, data: &[u8]);
    fn size(&mut self, width: u32, height: u32);
    fn rgba(&self) -> Vec<u8>;
    fn web_fonts(&mut self, _html: &str, _assets: &std::path::Path) {}
}

macro_rules! pixels {
    ($t:ty $(, $extra:item)?) => {
        impl Pixels for $t {
            fn pending(&mut self) -> Vec<(String, bool)> {
                self.take_pending_images()
            }
            fn image(&mut self, url: &str, data: &[u8]) {
                self.load_image_data(url, data)
            }
            fn size(&mut self, width: u32, height: u32) {
                self.resize(width, height)
            }
            fn rgba(&self) -> Vec<u8> {
                self.pixels().to_vec()
            }
            $($extra)?
        }
    };
}
pixels!(Stock);
pixels!(
    Patched,
    fn web_fonts(&mut self, html: &str, assets: &std::path::Path) {
        // litehtml ignores @font-face, so the embedder has to register fonts.
        for face in html.split("@font-face").skip(1) {
            let block = face.split('}').next().unwrap_or("");
            let Some(url) = block.split("url(").nth(1).and_then(|s| s.split(')').next()) else {
                continue;
            };
            let url = url.trim_matches(['"', '\'']);
            let Some(family) = block
                .split("font-family:")
                .nth(1)
                .and_then(|s| s.split(';').next())
            else {
                continue;
            };
            if let Some(bytes) = resources::load(url, assets) {
                self.add_font(family.trim().trim_matches(['"', '\'']), bytes);
            }
        }
    }
);

pub struct LiteHtml {
    patched: bool,
}

impl LiteHtml {
    pub fn patched() -> Self {
        Self { patched: true }
    }
    pub fn stock() -> Self {
        Self { patched: false }
    }
}

impl Engine for LiteHtml {
    fn render(&mut self, job: &Job) -> Frame {
        if self.patched {
            let mut container = Patched::new(job.width, job.height);
            if job.print_media {
                container.set_media_type(MediaType::Print);
            }
            render(container, job)
        } else {
            render(Stock::new(job.width, job.height), job)
        }
    }
}

fn render<C: Pixels + 'static>(mut container: C, job: &Job) -> Frame {
    let t0 = Instant::now();
    container.web_fonts(&job.html, &job.assets);
    // First pass discovers image URLs and the content height.
    let content = {
        let mut doc = Document::from_html(&job.html, &mut container, None, None).expect("parse");
        let _ = doc.render(job.width as f32);
        doc.height()
    };
    let pending = container.pending();
    for (url, _) in pending {
        match resources::load(&url, &job.assets) {
            Some(bytes) => container.image(&url, &bytes),
            None => eprintln!("litehtml: unresolved fixture image"),
        }
    }
    let height = (content.ceil() as u32).clamp(job.height, MAX_HEIGHT);
    // Re-measure with images loaded.
    let height = {
        let mut doc = Document::from_html(&job.html, &mut container, None, None).expect("parse");
        let _ = doc.render(job.width as f32);
        (doc.height().ceil() as u32).clamp(job.height, MAX_HEIGHT).max(height.min(job.height))
    };
    let t1 = Instant::now();
    container.size(job.width, height);
    let (t2, t3);
    {
        let mut doc = Document::from_html(&job.html, &mut container, None, None).expect("parse");
        let _ = doc.render(job.width as f32);
        t2 = Instant::now();
        let all = Position { x: 0.0, y: 0.0, width: job.width as f32, height: height as f32 };
        doc.draw(DrawContext::default(), 0.0, 0.0, Some(all));
        t3 = Instant::now();
    }
    // The page canvas is white; composite premultiplied pixels over it.
    let mut rgba = container.rgba();
    for px in rgba.chunks_exact_mut(4) {
        let under = 255 - px[3];
        for channel in px.iter_mut() {
            *channel = channel.saturating_add(under);
        }
    }
    Frame {
        width: job.width,
        height,
        rgba,
        // parse_ms here covers image discovery plus the height pre-pass.
        parse_ms: (t1 - t0).as_secs_f64() * 1000.0,
        layout_ms: (t2 - t1).as_secs_f64() * 1000.0,
        paint_ms: (t3 - t2).as_secs_f64() * 1000.0,
        retained: Some(Box::new(container)),
    }
}
