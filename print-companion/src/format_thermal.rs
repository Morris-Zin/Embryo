use crate::models::ReceiptPayload;

const ESC: u8 = 0x1b;
const GS: u8 = 0x1d;
const MIN_WIDTH: usize = 32;
const WIDE_LAYOUT_MIN_WIDTH: usize = 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
}

#[derive(Debug, Clone)]
struct StyledLine {
    text: String,
    align: Align,
    bold: bool,
}

impl StyledLine {
    fn left(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            align: Align::Left,
            bold: false,
        }
    }

    fn center(text: impl Into<String>, bold: bool) -> Self {
        Self {
            text: text.into(),
            align: Align::Center,
            bold,
        }
    }

    fn bold_left(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            align: Align::Left,
            bold: true,
        }
    }
}

pub fn render_escpos(payload: &ReceiptPayload, paper_width_chars: usize) -> Vec<u8> {
    let width = normalized_width(paper_width_chars);
    let lines = build_lines(payload, width);
    let dot_width = raster_dot_width(width);
    let mut out = Vec::new();
    out.extend_from_slice(&[ESC, b'@']);
    out.extend_from_slice(&[ESC, b't', 0]);

    for line in lines {
        if needs_raster(&line.text) {
            if let Some(raster) = render_line_raster_gs_v0(&line, dot_width) {
                out.extend_from_slice(&[ESC, b'a', 0, ESC, b'E', 0]);
                out.extend_from_slice(&raster);
                continue;
            }
        }
        out.extend_from_slice(&[ESC, b'a', if line.align == Align::Center { 1 } else { 0 }]);
        out.extend_from_slice(&[ESC, b'E', if line.bold { 1 } else { 0 }]);
        out.extend_from_slice(ascii_fallback(&line.text).as_bytes());
        out.push(b'\n');
    }

    out.extend_from_slice(&[ESC, b'E', 0, ESC, b'a', 0]);
    out.extend_from_slice(&[b'\n'; 5]);
    out.extend_from_slice(&[GS, b'V', 1]);
    out
}

pub fn render_text_preview(payload: &ReceiptPayload, paper_width_chars: usize) -> String {
    let width = normalized_width(paper_width_chars);
    let lines = build_lines(payload, width);
    let mut out = String::new();

    for line in lines {
        let text = sanitize_preview_text(&line.text);
        let text = if line.align == Align::Center {
            center_text(&text, width)
        } else {
            text
        };
        out.push_str(&text);
        out.push('\n');
    }

    out.push_str("\n\n[partial cut]\n");
    out
}

fn raster_dot_width(paper_width_chars: usize) -> usize {
    if paper_width_chars < WIDE_LAYOUT_MIN_WIDTH {
        384
    } else {
        576
    }
}

fn sanitize_preview_text(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

fn needs_raster(text: &str) -> bool {
    text.chars().any(|ch| ascii_fallback_char(ch).is_none())
}

#[cfg(target_os = "windows")]
fn render_line_raster_gs_v0(line: &StyledLine, dot_width: usize) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::Foundation::SIZE;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, ExtTextOutW,
        GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, FF_DONTCARE,
        FW_BOLD, FW_NORMAL, OUT_TT_PRECIS, TRANSPARENT,
    };

    const ANTIALIASED_QUALITY: u32 = 4;

    let clean = sanitize_preview_text(&line.text);
    if clean.trim().is_empty() {
        return None;
    }

    let dot_width = (dot_width + 7) & !7;
    let width_bytes = dot_width / 8;
    let height: usize = 32;

    let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
    if dc.is_null() {
        return None;
    }

    struct DcGuard(*mut c_void);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            unsafe {
                DeleteDC(self.0);
            }
        }
    }
    struct ObjGuard(*mut c_void);
    impl Drop for ObjGuard {
        fn drop(&mut self) {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
    let _dc_guard = DcGuard(dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: dot_width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [unsafe { std::mem::zeroed() }],
    };

    let mut bits: *mut c_void = ptr::null_mut();
    let bitmap = unsafe {
        CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0)
    };
    if bitmap.is_null() || bits.is_null() {
        return None;
    }
    let _bmp_guard = ObjGuard(bitmap);
    let old_bmp = unsafe { SelectObject(dc, bitmap) };

    let mut face = [0u16; 32];
    for (dst, src) in face.iter_mut().zip("Myanmar Text".encode_utf16()) {
        *dst = src;
    }
    let weight = if line.bold { FW_BOLD } else { FW_NORMAL } as i32;
    let font = unsafe {
        CreateFontW(
            -22,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_TT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        )
    };
    if font.is_null() {
        unsafe {
            SelectObject(dc, old_bmp);
        }
        return None;
    }
    let _font_guard = ObjGuard(font);
    let old_font = unsafe { SelectObject(dc, font) };

    let pixel_count = dot_width * height;
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits as *mut u32, pixel_count) };
    pixels.fill(0x00FF_FFFF);

    let wide: Vec<u16> = clean.encode_utf16().collect();
    let mut extent = SIZE { cx: 0, cy: 0 };
    unsafe {
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x0000_0000);
        GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut extent);
    }

    let x = if line.align == Align::Center && extent.cx > 0 && (extent.cx as usize) < dot_width {
        ((dot_width - extent.cx as usize) / 2) as i32
    } else {
        0
    };
    let y = if extent.cy > 0 && (extent.cy as usize) < height {
        ((height - extent.cy as usize) / 2) as i32
    } else {
        0
    };

    let drawn = unsafe {
        ExtTextOutW(
            dc,
            x,
            y,
            0,
            ptr::null(),
            wide.as_ptr(),
            wide.len() as u32,
            ptr::null(),
        )
    };

    unsafe {
        SelectObject(dc, old_font);
        SelectObject(dc, old_bmp);
    }

    if drawn == 0 {
        return None;
    }

    let mut top_row = 0usize;
    let mut bottom_row = height;
    let row_has_ink = |row: usize| -> bool {
        let start = row * dot_width;
        pixels[start..start + dot_width].iter().any(|&px| {
            let b = px & 0xFF;
            let g = (px >> 8) & 0xFF;
            let r = (px >> 16) & 0xFF;
            (r + g + b) < 576
        })
    };
    while top_row < height && !row_has_ink(top_row) {
        top_row += 1;
    }
    if top_row == height {
        return None;
    }
    while bottom_row > top_row + 1 && !row_has_ink(bottom_row - 1) {
        bottom_row -= 1;
    }
    let top_row = top_row.saturating_sub(2);
    let bottom_row = (bottom_row + 2).min(height);
    let raster_height = bottom_row - top_row;

    let mut out = Vec::with_capacity(8 + width_bytes * raster_height);
    out.extend_from_slice(&[
        GS,
        b'v',
        b'0',
        0,
        (width_bytes & 0xFF) as u8,
        ((width_bytes >> 8) & 0xFF) as u8,
        (raster_height & 0xFF) as u8,
        ((raster_height >> 8) & 0xFF) as u8,
    ]);

    for row in top_row..bottom_row {
        let row_start = row * dot_width;
        for byte_col in 0..width_bytes {
            let mut byte = 0u8;
            for bit in 0..8 {
                let px = pixels[row_start + byte_col * 8 + bit];
                let b = px & 0xFF;
                let g = (px >> 8) & 0xFF;
                let r = (px >> 16) & 0xFF;
                if (r + g + b) < 576 {
                    byte |= 1u8 << (7 - bit);
                }
            }
            out.push(byte);
        }
    }

    Some(out)
}

#[cfg(not(target_os = "windows"))]
fn render_line_raster_gs_v0(_line: &StyledLine, _dot_width: usize) -> Option<Vec<u8>> {
    None
}

pub(crate) fn format_money(value: f64) -> String {
    let negative = value.is_sign_negative() && value != 0.0;
    let sign = if negative { "-" } else { "" };
    let decimal = decimal_text(value.abs());
    let (integer, fraction) = decimal
        .split_once('.')
        .map(|(integer, fraction)| (integer, fraction.trim_end_matches('0')))
        .unwrap_or((decimal.as_str(), ""));
    if fraction.is_empty() {
        format!("{}{}", sign, group_integer_text(integer))
    } else {
        let decimals = fraction.len().max(2);
        format!(
            "{}{}.{}{}",
            sign,
            group_integer_text(integer),
            fraction,
            "0".repeat(decimals - fraction.len())
        )
    }
}

pub(crate) fn format_qty(value: f64) -> String {
    let negative = value.is_sign_negative() && value != 0.0;
    let sign = if negative { "-" } else { "" };
    let decimal = decimal_text(value.abs());
    if let Some((integer, fraction)) = decimal.split_once('.') {
        let fraction = fraction.trim_end_matches('0');
        if fraction.is_empty() {
            format!("{sign}{integer}")
        } else {
            format!("{sign}{integer}.{fraction}")
        }
    } else {
        format!("{sign}{decimal}")
    }
}

fn decimal_text(value: f64) -> String {
    let text = format!("{}", value);
    let Some(exponent_at) = text.find(['e', 'E']) else {
        return text;
    };
    let (mantissa, exponent_text) = text.split_at(exponent_at);
    let Ok(exponent) = exponent_text[1..].parse::<i32>() else {
        return text;
    };
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i32;
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let new_point = point + exponent;
    if new_point <= 0 {
        format!("0.{}{}", "0".repeat((-new_point) as usize), digits)
    } else if new_point as usize >= digits.len() {
        format!(
            "{}{}",
            digits,
            "0".repeat(new_point as usize - digits.len())
        )
    } else {
        let split = new_point as usize;
        format!("{}.{}", &digits[..split], &digits[split..])
    }
}

fn build_lines(payload: &ReceiptPayload, width: usize) -> Vec<StyledLine> {
    let mut lines = Vec::new();
    lines.push(StyledLine::center(payload.shop_name.trim(), true));
    lines.push(StyledLine::center(payload.title.trim(), true));
    lines.push(StyledLine::center(payload.voucher_no.trim(), false));
    lines.push(StyledLine::left(separator(width)));
    lines.push(StyledLine::left(two_columns(
        "Date",
        payload.date.trim(),
        width,
    )));
    push_labeled_wrapped(&mut lines, "Customer", payload.party.trim(), width);
    lines.push(StyledLine::left(separator(width)));

    let wide_layout = (width >= WIDE_LAYOUT_MIN_WIDTH)
        .then(|| wide_columns(payload, width))
        .flatten();
    if let Some(columns) = wide_layout {
        lines.push(StyledLine::bold_left(wide_item_row(
            "ITEM", "QTY", "RATE", "AMOUNT", columns,
        )));
        lines.push(StyledLine::left(separator(width)));
        for item in &payload.lines {
            push_wide_item(&mut lines, item, columns);
        }
    } else {
        lines.push(StyledLine::bold_left(two_columns("ITEM", "AMOUNT", width)));
        lines.push(StyledLine::left(separator(width)));
        for item in &payload.lines {
            push_narrow_item(&mut lines, item, width);
        }
    }

    lines.push(StyledLine::left(separator(width)));
    let mut has_summary = false;
    if let Some(subtotal) = payload.subtotal {
        let differs_from_total = payload
            .total
            .is_some_and(|total| (total - subtotal).abs() > 1e-9);
        if payload.rounding_adjustment.is_some() || differs_from_total {
            push_two_columns_preserving_right(&mut lines, "Subtotal", &format_money(subtotal), width);
            has_summary = true;
        }
    }
    if let Some(adj) = payload.rounding_adjustment {
        if adj.abs() > 1e-9 {
            push_two_columns_preserving_right(&mut lines, "Rounding", &format_money(adj), width);
            has_summary = true;
        }
    }
    if let Some(total) = payload.total {
        let total_text = format_money(total);
        let total_start = lines.len();
        push_two_columns_preserving_right(&mut lines, "TOTAL", &total_text, width);
        for line in &mut lines[total_start..] {
            line.bold = true;
        }
        has_summary = true;
    }
    if let Some(mode) = payload.payment_mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        push_two_columns_preserving_right(&mut lines, "Payment", mode, width);
        has_summary = true;
    }
    if let Some(paid) = payload.paid_amount {
        push_two_columns_preserving_right(&mut lines, "Paid", &format_money(paid), width);
        has_summary = true;
    }
    if let Some(change) = payload.change_amount {
        if change.abs() > 1e-9 {
            push_two_columns_preserving_right(&mut lines, "Change", &format_money(change), width);
            has_summary = true;
        }
    }
    if has_summary {
        lines.push(StyledLine::left(separator(width)));
    }

    for footer_line in wrap_text(payload.footer.trim(), width) {
        lines.push(StyledLine::center(footer_line, false));
    }

    lines
}

fn push_wide_item(
    lines: &mut Vec<StyledLine>,
    item: &crate::models::ReceiptLine,
    columns: WideColumns,
) {
    let wrapped = wrap_text(&item.name, columns.name);
    let qty = format_qty(item.qty);
    let rate = format_money(item.rate);
    let amount = format_money(item.amount);

    for (index, part) in wrapped.iter().enumerate() {
        if index == 0 {
            lines.push(StyledLine::left(wide_item_row(
                part, &qty, &rate, &amount, columns,
            )));
        } else {
            lines.push(StyledLine::left(wide_item_row(part, "", "", "", columns)));
        }
    }
}

fn push_narrow_item(lines: &mut Vec<StyledLine>, item: &crate::models::ReceiptLine, width: usize) {
    let wrapped = wrap_text(&item.name, width);
    let amount = format_money(item.amount);
    for (index, part) in wrapped.iter().enumerate() {
        if index == 0 {
            push_two_columns_preserving_right(lines, part, &amount, width);
        } else {
            lines.push(StyledLine::left(part.clone()));
        }
    }
    let qty = format_qty(item.qty);
    let rate = format_money(item.rate);
    let detail = format!("  {qty} x {rate}");
    if display_len(&detail) <= width {
        lines.push(StyledLine::left(detail));
    } else {
        push_two_columns_preserving_right(lines, "  Qty", &qty, width);
        push_two_columns_preserving_right(lines, "  Rate", &rate, width);
    }
}

fn normalized_width(width: usize) -> usize {
    width.max(MIN_WIDTH)
}

fn separator(width: usize) -> String {
    "-".repeat(width)
}

#[derive(Debug, Clone, Copy)]
struct WideColumns {
    name: usize,
    qty: usize,
    rate: usize,
    amount: usize,
}

fn wide_columns(payload: &ReceiptPayload, width: usize) -> Option<WideColumns> {
    let qty = payload
        .lines
        .iter()
        .map(|line| display_len(&format_qty(line.qty)))
        .max()
        .unwrap_or(0)
        .max(5);
    let rate = payload
        .lines
        .iter()
        .map(|line| display_len(&format_money(line.rate)))
        .max()
        .unwrap_or(0)
        .max(10);
    let amount = payload
        .lines
        .iter()
        .map(|line| display_len(&format_money(line.amount)))
        .max()
        .unwrap_or(0)
        .max(12);
    let name = width.checked_sub(qty + rate + amount + 3)?;
    (name >= 8).then_some(WideColumns {
        name,
        qty,
        rate,
        amount,
    })
}

fn wide_item_row(name: &str, qty: &str, rate: &str, amount: &str, columns: WideColumns) -> String {
    let mut row = String::new();
    row.push_str(&pad_right(
        &truncate_chars(name, columns.name),
        columns.name,
    ));
    row.push(' ');
    row.push_str(&pad_left(qty, columns.qty));
    row.push(' ');
    row.push_str(&pad_left(rate, columns.rate));
    row.push(' ');
    row.push_str(&pad_left(amount, columns.amount));
    row
}

fn push_labeled_wrapped(lines: &mut Vec<StyledLine>, label: &str, value: &str, width: usize) {
    let label_len = display_len(label);
    let value_len = display_len(value);
    if label_len + 1 + value_len <= width {
        lines.push(StyledLine::left(two_columns(label, value, width)));
        return;
    }
    let wrapped = wrap_text(value, width.saturating_sub(2).max(1));
    lines.push(StyledLine::left(format!("{label}:")));
    for part in wrapped {
        lines.push(StyledLine::left(format!("  {part}")));
    }
}

fn two_columns(left: &str, right: &str, width: usize) -> String {
    let right_len = display_len(right);
    if right_len >= width {
        return truncate_chars(right, width);
    }
    let left_width = width.saturating_sub(right_len + 1);
    let left_part = pad_right(&truncate_chars(left, left_width), left_width);
    format!("{} {}", left_part, right)
}

fn push_two_columns_preserving_right(
    lines: &mut Vec<StyledLine>,
    left: &str,
    right: &str,
    width: usize,
) {
    let right_len = display_len(right);
    if right_len < width {
        let left_width = width.saturating_sub(right_len + 1);
        if display_len(left) <= left_width {
            lines.push(StyledLine::left(two_columns(left, right, width)));
            return;
        }
    }
    if !left.trim().is_empty() {
        lines.push(StyledLine::left(left.to_string()));
    }
    push_right_text(lines, right, width);
}

fn push_right_text(lines: &mut Vec<StyledLine>, text: &str, width: usize) {
    if display_len(text) <= width {
        lines.push(StyledLine::left(pad_left(text, width)));
        return;
    }
    let chars: Vec<char> = text.chars().collect();
    for chunk in chars.chunks(width.max(1)) {
        lines.push(StyledLine::left(chunk.iter().collect::<String>()));
    }
}

fn center_text(text: &str, width: usize) -> String {
    let len = display_len(text);
    if len >= width {
        return truncate_chars(text, width);
    }
    let left = (width - len) / 2;
    format!("{}{}", " ".repeat(left), text)
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if text.trim().is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut remaining = word.to_string();
        while display_len(&remaining) > width {
            let part = truncate_chars(&remaining, width);
            let split_at = part.len();
            lines.push(part);
            remaining = remaining[split_at..].to_string();
        }

        let word_len = display_len(&remaining);
        let current_len = display_len(&current);
        if current.is_empty() {
            current = remaining;
        } else if current_len + 1 + word_len <= width {
            current.push(' ');
            current.push_str(&remaining);
        } else {
            lines.push(current);
            current = remaining;
        }
    }

    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn display_len(text: &str) -> usize {
    text.chars().count()
}

fn pad_right(text: &str, width: usize) -> String {
    let len = display_len(text);
    if len >= width {
        text.to_string()
    } else {
        format!("{}{}", text, " ".repeat(width - len))
    }
}

fn pad_left(text: &str, width: usize) -> String {
    let len = display_len(text);
    if len >= width {
        text.to_string()
    } else {
        format!("{}{}", " ".repeat(width - len), text)
    }
}

fn group_integer_text(digits: &str) -> String {
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn ascii_fallback_char(ch: char) -> Option<char> {
    match ch {
        '‘' | '’' => Some('\''),
        '“' | '”' => Some('"'),
        '–' | '—' => Some('-'),
        '…' => Some('.'),
        '°' => Some('o'),
        '€' => Some('E'),
        '£' => Some('L'),
        '¥' => Some('Y'),
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => Some('a'),
        'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => Some('A'),
        'é' | 'è' | 'ê' | 'ë' => Some('e'),
        'É' | 'È' | 'Ê' | 'Ë' => Some('E'),
        'í' | 'ì' | 'î' | 'ï' => Some('i'),
        'Í' | 'Ì' | 'Î' | 'Ï' => Some('I'),
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => Some('o'),
        'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' => Some('O'),
        'ú' | 'ù' | 'û' | 'ü' => Some('u'),
        'Ú' | 'Ù' | 'Û' | 'Ü' => Some('U'),
        'ñ' => Some('n'),
        'Ñ' => Some('N'),
        'ç' => Some('c'),
        'Ç' => Some('C'),
        c if c.is_ascii() && !c.is_control() => Some(c),
        _ => None,
    }
}

pub(crate) fn ascii_fallback(text: &str) -> String {
    text.chars()
        .map(|ch| ascii_fallback_char(ch).unwrap_or('?'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{PrinterType, ReceiptLine};

    fn sample_payload() -> ReceiptPayload {
        ReceiptPayload {
            printer_type: PrinterType::Voucher,
            voucher_no: "SINV-0001".to_string(),
            title: "Khit Me Sales Voucher".to_string(),
            shop_name: "Dist Hub 1".to_string(),
            date: "2026-11-26 16:00:00".to_string(),
            party: "Walk-in Customer".to_string(),
            lines: vec![ReceiptLine {
                name: "Product Sample A".to_string(),
                qty: 5.0,
                rate: 11760.0,
                amount: 58800.0,
            }],
            total: Some(58800.0),
            footer: "Thank you!".to_string(),
            currency: None,
            currency_precision: None,
            subtotal: None,
            rounding_adjustment: None,
            payment_mode: None,
            paid_amount: None,
            change_amount: None,
            reprint: false,
        }
    }

    #[test]
    fn escpos_starts_with_init_codepage_and_ends_with_partial_cut() {
        let bytes = render_escpos(&sample_payload(), 48);
        assert_eq!(&bytes[..5], &[0x1b, b'@', 0x1b, b't', 0]);
        assert_eq!(&bytes[bytes.len() - 3..], &[0x1d, b'V', 1]);
    }

    #[test]
    fn wide_preview_aligns_numeric_columns_within_48_chars() {
        let preview = render_text_preview(&sample_payload(), 48);
        let item_line = preview
            .lines()
            .find(|line| line.contains("Product Sample A"))
            .unwrap();

        assert_eq!(item_line.chars().count(), 48);
        assert!(item_line.ends_with("      58,800"));
        assert!(item_line.contains("    5"));
        assert!(item_line.contains("11,760"));
    }

    #[test]
    fn narrow_preview_uses_two_line_layout_for_58mm_width() {
        let preview = render_text_preview(&sample_payload(), 32);
        assert!(preview
            .lines()
            .any(|line| line.contains("Product Sample A")));
        assert!(preview.lines().any(|line| line.contains("5 x 11,760")));
        for line in preview
            .lines()
            .filter(|line| !line.contains("[partial cut]"))
        {
            assert!(line.chars().count() <= 32, "line too wide: {line:?}");
        }
    }

    #[test]
    fn long_item_names_wrap_without_exceeding_width() {
        let mut payload = sample_payload();
        payload.lines[0].name =
            "A very long product name that must wrap across receipt lines".to_string();
        let preview = render_text_preview(&payload, 48);
        assert!(preview.contains("must wrap"));
        for line in preview
            .lines()
            .filter(|line| !line.contains("[partial cut]"))
        {
            assert!(line.chars().count() <= 48, "line too wide: {line:?}");
        }
    }

    #[test]
    fn escpos_handles_myanmar_unicode_without_corrupting_preview() {
        let mut payload = sample_payload();
        payload.shop_name = "ဆိုင် — Café".to_string();
        let preview = render_text_preview(&payload, 48);
        assert!(preview.contains("ဆိုင်"));
        let bytes = render_escpos(&payload, 48);
        assert_eq!(&bytes[..5], &[0x1b, b'@', 0x1b, b't', 0]);
        assert_eq!(&bytes[bytes.len() - 3..], &[0x1d, b'V', 1]);
        #[cfg(target_os = "windows")]
        {
            let gs_v0 = [0x1d, b'v', b'0', 0];
            let pos = bytes
                .windows(4)
                .position(|window| window == gs_v0)
                .expect("expected ESC/POS GS v 0 raster command for Myanmar text");
            let x_bytes = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
            let y_dots = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
            assert_eq!(x_bytes, 576 / 8);
            assert!(y_dots > 0);
            let raster_data = &bytes[pos + 8..pos + 8 + x_bytes * y_dots];
            assert!(raster_data.iter().any(|&b| b != 0));
        }
        #[cfg(not(target_os = "windows"))]
        {
            assert!(bytes.iter().all(|byte| *byte < 128));
        }
    }

    #[test]
    fn thermal_renders_optional_rounding_and_payment_fields_and_wraps_party() {
        let mut payload = sample_payload();
        payload.party = "Myanmar Wholesale Trading Company Limited Yangon".to_string();
        payload.subtotal = Some(58750.0);
        payload.rounding_adjustment = Some(50.0);
        payload.payment_mode = Some("Cash".to_string());
        payload.paid_amount = Some(60000.0);
        payload.change_amount = Some(1200.0);
        let preview = render_text_preview(&payload, 32);
        assert!(preview.contains("Myanmar Wholesale"));
        assert!(preview.contains("Yangon"));
        assert!(preview.contains("Subtotal"));
        assert!(preview.contains("58,750"));
        assert!(preview.contains("Rounding"));
        assert!(preview.contains("Cash"));
        assert!(preview.contains("60,000"));
        assert!(preview.contains("1,200"));
    }

    #[test]
    fn total_is_bold_in_escpos_command_stream() {
        let bytes = render_escpos(&sample_payload(), 48);
        let needle = [0x1b, b'E', 1];
        assert!(bytes.windows(3).any(|window| window == needle));
    }

    #[test]
    fn formats_grouped_money_and_compact_quantities() {
        assert_eq!(format_money(58800.0), "58,800");
        assert_eq!(format_money(1234.5), "1,234.50");
        assert_eq!(format_money(-1200.0), "-1,200");
        assert_eq!(format_qty(5.0), "5");
        assert_eq!(format_qty(1.25), "1.25");
    }

    #[test]
    fn payload_precision_is_not_capped() {
        assert_eq!(format_qty(0.0004), "0.0004");
        assert_eq!(format_qty(0.9999), "0.9999");
        assert_eq!(format_money(1.234), "1.234");
        assert_eq!(format_money(0.005), "0.005");
    }

    #[test]
    fn wide_layout_never_truncates_numeric_fields() {
        for (qty, rate, amount, expected) in [
            (12.345, 500.0, 6172.5, "12.345"),
            (1.0, 100_000_000.0, 100_000_000.0, "100,000,000"),
            (20.0, 50_000_000.0, 1_000_000_000.0, "1,000,000,000"),
        ] {
            let mut payload = sample_payload();
            payload.lines[0].qty = qty;
            payload.lines[0].rate = rate;
            payload.lines[0].amount = amount;
            payload.total = Some(amount);
            let preview = render_text_preview(&payload, 48);
            assert!(
                preview.contains(expected),
                "missing {expected} in {preview}"
            );
            for line in preview
                .lines()
                .filter(|line| !line.contains("[partial cut]"))
            {
                assert!(line.chars().count() <= 48, "line too wide: {line:?}");
            }
        }
    }
}
