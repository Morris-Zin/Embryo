use std::{path::PathBuf, sync::Arc, time::Instant};

use anyrender::{render_to_buffer, PaintScene as _};
use anyrender_vello_cpu::VelloCpuImageRenderer;
use blitz_dom::{DocumentConfig, MediaType};
use blitz_html::HtmlDocument;
use blitz_paint::paint_scene;
use blitz_traits::{
    net::{Bytes, NetHandler, NetProvider, Request},
    shell::{ColorScheme, Viewport},
};
use parley::FontContext;
use peniko::{kurbo::Rect, Color, Fill};

use crate::{resources, Engine, Frame, Job, MAX_HEIGHT};

/// Synchronous, offline net provider. No tokio, no HTTP stack.
struct LocalNet(PathBuf);

impl NetProvider for LocalNet {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        let body = resources::load(&url, &self.0).unwrap_or_else(|| {
            eprintln!("blitz: unresolved fixture resource");
            Vec::new()
        });
        handler.bytes(url, Bytes::from(body));
    }
}

#[derive(Default)]
pub struct Blitz {
    /// System font index, built once and shared by every document.
    fonts: Option<FontContext>,
}

impl Engine for Blitz {
    fn render(&mut self, job: &Job) -> Frame {
        let t0 = Instant::now();
        let fonts = self.fonts.get_or_insert_with(FontContext::new).clone();
        let mut doc = HtmlDocument::from_html(
            &job.html,
            DocumentConfig {
                base_url: Some(resources::BASE_URL.to_owned()),
                net_provider: Some(Arc::new(LocalNet(job.assets.clone()))),
                viewport: Some(Viewport::new(job.width, job.height, 1.0, ColorScheme::Light)),
                font_ctx: Some(fonts),
                media_type: job.print_media.then(MediaType::print),
                ..Default::default()
            },
        );
        let t1 = Instant::now();
        // Resources resolve synchronously but are delivered through the
        // document's message queue, so resolve until it drains.
        for _ in 0..4 {
            doc.resolve(0.0);
        }
        let t2 = Instant::now();
        let content = doc.root_element().final_layout().size.height.ceil() as u32;
        let (width, height) = (job.width, content.clamp(job.height, MAX_HEIGHT));
        let rgba = render_to_buffer::<VelloCpuImageRenderer, _>(
            |scene| {
                scene.fill(
                    Fill::NonZero,
                    Default::default(),
                    Color::WHITE,
                    Default::default(),
                    &Rect::new(0.0, 0.0, width as f64, height as f64),
                );
                paint_scene(scene, &mut doc, 1.0, width, height, 0, 0);
            },
            width,
            height,
        );
        let t3 = Instant::now();
        Frame {
            width,
            height,
            rgba,
            parse_ms: (t1 - t0).as_secs_f64() * 1000.0,
            layout_ms: (t2 - t1).as_secs_f64() * 1000.0,
            paint_ms: (t3 - t2).as_secs_f64() * 1000.0,
            retained: Some(Box::new(doc)),
        }
    }
}
