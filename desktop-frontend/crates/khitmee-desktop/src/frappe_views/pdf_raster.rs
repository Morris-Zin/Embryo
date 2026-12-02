use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::{color::palette::css::WHITE, Pixmap};
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use std::sync::Arc;

pub const DEFAULT_ZOOM: u16 = 100;
pub const MIN_ZOOM: u16 = 50;
pub const MAX_ZOOM: u16 = 200;

/// Renders exactly one page. The short-lived cache releases decoded resources
/// when the job completes, regardless of how many pages are in the PDF.
pub fn render_page(
    bytes: Arc<Vec<u8>>,
    page_index: usize,
    zoom: u16,
) -> Result<(usize, Pixmap), String> {
    let pdf = Pdf::new(bytes).map_err(|err| format!("Could not read ERP PDF: {err:?}"))?;
    let pages = pdf.pages();
    let page = pages
        .get(page_index)
        .ok_or_else(|| format!("Page {} is missing from the ERP PDF", page_index + 1))?;
    let (width, height) = page.render_dimensions();
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err("The ERP PDF page has invalid dimensions".to_owned());
    }
    // Convert PDF points to logical pixels at 96 dpi. Bound the bitmap for
    // oversized custom paper sizes while preserving the PDF's aspect ratio.
    let requested_scale = (96.0 / 72.0) * f32::from(zoom.clamp(MIN_ZOOM, MAX_ZOOM)) / 100.0;
    let scale = requested_scale.min(2560.0 / width.max(height));
    if width * scale < 1.0 || height * scale < 1.0 {
        return Err("The ERP PDF page is too narrow to preview at this zoom".to_owned());
    }
    let settings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        bg_color: WHITE,
    };
    let pixels = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &settings,
    );
    Ok((pages.len(), pixels))
}
