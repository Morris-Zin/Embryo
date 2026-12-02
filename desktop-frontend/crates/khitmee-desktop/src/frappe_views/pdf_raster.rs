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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn selected_pdf_page_keeps_its_own_dimensions_at_each_zoom() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 144] /Contents 5 0 R >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] /Contents 5 0 R >>",
            "<< /Length 0 >>\nstream\n\nendstream",
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let xref_offset = pdf.len();
        pdf.push_str("xref\n0 6\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            pdf,
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .unwrap();
        let bytes = Arc::new(pdf.into_bytes());
        let (count, portrait) = render_page(bytes.clone(), 0, 100).unwrap();
        let (_, landscape) = render_page(bytes.clone(), 1, 200).unwrap();
        assert_eq!(count, 2);
        assert_eq!((portrait.width(), portrait.height()), (96, 192));
        assert_eq!((landscape.width(), landscape.height()), (384, 192));
        assert!(render_page(bytes, 2, 100).is_err());
    }
}
