//! Windows fallback for sites that can render a print format as HTML but cannot export it as PDF.

#[cfg(windows)]
pub(super) fn to_pdf(
    base_url: &str,
    preview: &khitmee_erp::views::PrintHtmlAndStyle,
    paper_size: &str,
    orientation: &str,
    default_paper: &str,
    fetch_private: impl Fn(&str) -> Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let edge = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join(r"Microsoft\Edge\Application\msedge.exe"))
        .find(|path| path.is_file())
        .ok_or("Microsoft Edge is unavailable for HTML print preview")?;
    let origin = reqwest::Url::parse(base_url)
        .map_err(|err| format!("Invalid ERPNext URL: {err}"))?
        .origin()
        .ascii_serialization();
    let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
    let html = dir.path().join("preview.html");
    let pdf = dir.path().join("preview.pdf");
    let size = page_size_rule(paper_size, orientation, default_paper, &preview.style);
    let page = preview_page_html(preview, &origin, &size, &fetch_private);
    std::fs::write(&html, page).map_err(|err| err.to_string())?;
    let url = reqwest::Url::from_file_path(&html).map_err(|_| "Invalid preview path")?;
    let mut worker = Command::new(edge)
        .arg("--headless")
        .arg("--no-first-run")
        .arg("--disable-extensions")
        .arg("--disable-background-networking")
        .arg("--no-pdf-header-footer")
        .arg(format!("--user-data-dir={}", dir.path().join("browser").display()))
        .arg(format!("--print-to-pdf={}", pdf.display()))
        .arg(url.as_str())
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| err.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if worker.try_wait().map_err(|err| err.to_string())?.is_some() {
            return std::fs::read(pdf).map_err(|err| format!("Could not render ERPNext print HTML: {err}"));
        }
        if Instant::now() >= deadline {
            let _ = worker.kill();
            let _ = worker.wait();
            return Err("HTML print rendering timed out".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(any(windows, test))]
const PAPER_SIZES: &[&str] = &["A3", "A4", "A5", "Letter", "Legal", "Tabloid"];

/// The `size` declaration for the wrapper's `@page` rule. An explicit choice wins. With both
/// left at "Default", the print format's own `@page size` is kept, else the site's Print
/// Settings page size applies (Edge would otherwise use its locale default).
#[cfg(any(windows, test))]
fn page_size_rule(paper_size: &str, orientation: &str, default_paper: &str, format_style: &str) -> String {
    let explicit_paper = PAPER_SIZES.contains(&paper_size);
    let layout = match orientation {
        "Landscape" => " landscape",
        "Portrait" => " portrait",
        _ => "",
    };
    if !explicit_paper && layout.is_empty() && style_sets_page_size(format_style) {
        return String::new();
    }
    let paper = if explicit_paper {
        paper_size
    } else if PAPER_SIZES.contains(&default_paper) {
        default_paper
    } else {
        "A4"
    };
    format!("size: {paper}{layout}; ")
}

#[cfg(any(windows, test))]
fn style_sets_page_size(style: &str) -> bool {
    let lower = style.to_ascii_lowercase();
    lower.match_indices("@page").any(|(at, _)| {
        lower[at..].split('}').next().is_some_and(|block| block.contains("size"))
    })
}

#[cfg(any(windows, test))]
fn escape_style_end_tags(css: &str) -> String {
    let style_end_re = regex::Regex::new(r"(?i)</style").expect("static style end pattern");
    style_end_re
        .replace_all(css, |captures: &regex::Captures| format!("<\\{}", &captures[0][1..]))
        .into_owned()
}

#[cfg(any(windows, test))]
fn html_attribute(tag: &str, attribute: &str) -> Option<String> {
    let attribute_re = regex::Regex::new(&format!(
        r#"(?is)(?:^|\s){}\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#,
        regex::escape(attribute),
    ))
    .expect("static HTML attribute pattern");
    let captures = attribute_re.captures(tag)?;
    let value = (1..=3).find_map(|index| captures.get(index))?.as_str();
    Some(value.replace("&amp;", "&"))
}

#[cfg(any(windows, test))]
fn escape_html_attribute(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(any(windows, test))]
fn active_media_condition(media: Option<String>) -> Option<String> {
    let media = media?;
    let media = media.trim();
    (!media.is_empty() && !media.eq_ignore_ascii_case("all")).then(|| media.to_owned())
}

#[cfg(any(windows, test))]
fn media_is_safe_for_css_wrapper(media: &str) -> bool {
    !media
        .chars()
        .any(|character| character.is_control() || matches!(character, '{' | '}' | ';' | '"' | '\'' | '\\'))
}

#[cfg(any(windows, test))]
fn condition_stylesheet_for_media(css: &str, media: Option<&str>) -> String {
    let Some(media) = media else {
        return css.to_owned();
    };
    // The style element's media attribute is the authoritative condition. The wrapper makes the
    // condition visible in the stylesheet itself, but cannot contain a top-level @import.
    if media_is_safe_for_css_wrapper(media) && !css.to_ascii_lowercase().contains("@import") {
        format!("@media {media} {{\n{css}\n}}")
    } else {
        css.to_owned()
    }
}

#[cfg(any(windows, test))]
fn css_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

#[cfg(any(windows, test))]
fn css_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte >= 0x80 || matches!(byte, b'_' | b'-')
}

#[cfg(any(windows, test))]
fn starts_with_ascii_case(bytes: &[u8], start: usize, needle: &str) -> bool {
    bytes
        .get(start..start.saturating_add(needle.len()))
        .is_some_and(|slice| slice.eq_ignore_ascii_case(needle.as_bytes()))
}

#[cfg(any(windows, test))]
fn skip_css_comment(bytes: &[u8], start: usize) -> usize {
    let mut cursor = start + 2;
    while cursor + 1 < bytes.len() {
        if bytes[cursor] == b'*' && bytes[cursor + 1] == b'/' {
            return cursor + 2;
        }
        cursor += 1;
    }
    bytes.len()
}

#[cfg(any(windows, test))]
fn skip_css_string_bytes(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut cursor = start + 1;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\\' {
            cursor = (cursor + 2).min(bytes.len());
        } else if bytes[cursor] == quote {
            return cursor + 1;
        } else {
            cursor += 1;
        }
    }
    bytes.len()
}

#[cfg(any(windows, test))]
fn skip_css_whitespace_and_comments(bytes: &[u8], mut cursor: usize) -> usize {
    loop {
        while cursor < bytes.len() && css_whitespace(bytes[cursor]) {
            cursor += 1;
        }
        if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'*' {
            cursor = skip_css_comment(bytes, cursor);
        } else {
            return cursor;
        }
    }
}

#[cfg(any(windows, test))]
fn parse_css_quoted_string(css: &str, start: usize) -> Option<(usize, usize, usize, bool)> {
    let bytes = css.as_bytes();
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut cursor = start + 1;
    let mut escaped = false;
    while cursor < bytes.len() {
        if bytes[cursor] == b'\\' {
            escaped = true;
            cursor = (cursor + 2).min(bytes.len());
        } else if bytes[cursor] == quote {
            return Some((cursor + 1, start + 1, cursor, escaped));
        } else {
            cursor += 1;
        }
    }
    None
}

#[cfg(any(windows, test))]
fn find_css_url_function_end(bytes: &[u8], mut cursor: usize) -> Option<usize> {
    let mut nested = 0usize;
    while cursor < bytes.len() {
        if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'*' {
            cursor = skip_css_comment(bytes, cursor);
            continue;
        }
        if matches!(bytes[cursor], b'"' | b'\'') {
            cursor = skip_css_string_bytes(bytes, cursor);
            continue;
        }
        match bytes[cursor] {
            b'\\' => cursor = (cursor + 2).min(bytes.len()),
            b'(' => {
                nested += 1;
                cursor += 1;
            }
            b')' if nested == 0 => return Some(cursor + 1),
            b')' => {
                nested -= 1;
                cursor += 1;
            }
            _ => cursor += 1,
        }
    }
    None
}

#[cfg(any(windows, test))]
struct CssUrlReference {
    end: usize,
    value_start: usize,
    value_end: usize,
    escaped: bool,
    quoted: bool,
}

#[cfg(any(windows, test))]
fn parse_css_url_reference(css: &str, start: usize) -> Option<CssUrlReference> {
    let bytes = css.as_bytes();
    if !starts_with_ascii_case(bytes, start, "url") || bytes.get(start + 3) != Some(&b'(') {
        return None;
    }
    let mut cursor = skip_css_whitespace_and_comments(bytes, start + 4);
    if cursor >= bytes.len() {
        return None;
    }
    if matches!(bytes[cursor], b'"' | b'\'') {
        let (_, value_start, value_end, escaped) = parse_css_quoted_string(css, cursor)?;
        cursor = skip_css_whitespace_and_comments(bytes, value_end + 1);
        let end = find_css_url_function_end(bytes, cursor)?;
        Some(CssUrlReference {
            end,
            value_start,
            value_end,
            escaped,
            quoted: true,
        })
    } else {
        let value_start = cursor;
        let mut escaped = false;
        while cursor < bytes.len() && bytes[cursor] != b')' {
            if bytes[cursor] == b'\\' {
                escaped = true;
                cursor = (cursor + 2).min(bytes.len());
            } else if matches!(bytes[cursor], b'"' | b'\'' | b'(') {
                return None;
            } else {
                cursor += 1;
            }
        }
        if cursor >= bytes.len() {
            return None;
        }
        let mut value_end = cursor;
        while value_end > value_start && css_whitespace(bytes[value_end - 1]) {
            value_end -= 1;
        }
        if css[value_start..value_end].bytes().any(css_whitespace) {
            return None;
        }
        Some(CssUrlReference {
            end: cursor + 1,
            value_start,
            value_end,
            escaped,
            quoted: false,
        })
    }
}

#[cfg(any(windows, test))]
fn reference_has_url_scheme(reference: &str) -> bool {
    let bytes = reference.as_bytes();
    let Some(colon) = bytes.iter().position(|byte| *byte == b':') else {
        return false;
    };
    colon > 0
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..colon]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

#[cfg(any(windows, test))]
fn escape_css_quoted_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\'' => escaped.push_str("\\'"),
            '\n' => escaped.push_str("\\a "),
            '\r' => escaped.push_str("\\d "),
            '\x0c' => escaped.push_str("\\c "),
            character if character.is_control() => escaped.push_str(&format!("\\{:x} ", character as u32)),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(any(windows, test))]
fn rewritten_css_reference(reference: &str, base: &reqwest::Url) -> Option<Option<String>> {
    if reference.contains('\\') {
        return None;
    }
    let reference = reference.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r' | '\x0c'));
    if reference.is_empty()
        || reference.starts_with('#')
        || reference.starts_with('/')
        || reference_has_url_scheme(reference)
    {
        return Some(None);
    }
    base.join(reference)
        .ok()
        .map(|resolved| Some(resolved.to_string()))
}

/// Resolve relative resource references before a stylesheet loses its URL by being inlined.
/// CSS strings and comments are skipped; malformed or escaped references make the caller keep the
/// original link instead of guessing at browser escape decoding.
#[cfg(any(windows, test))]
fn rewrite_css_resource_urls(css: &str, base_url: &str) -> Option<String> {
    let base = reqwest::Url::parse(base_url).ok()?;
    let bytes = css.as_bytes();
    let mut rewritten = String::with_capacity(css.len());
    let mut copied = 0usize;
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        if cursor + 1 < bytes.len() && bytes[cursor] == b'/' && bytes[cursor + 1] == b'*' {
            cursor = skip_css_comment(bytes, cursor);
            continue;
        }
        if matches!(bytes[cursor], b'"' | b'\'') {
            cursor = skip_css_string_bytes(bytes, cursor);
            continue;
        }
        if bytes[cursor] == b'@'
            && starts_with_ascii_case(bytes, cursor, "@import")
            && bytes
                .get(cursor + "@import".len())
                .is_none_or(|byte| !css_identifier_byte(*byte))
        {
            let after_keyword = cursor + "@import".len();
            let reference_start = skip_css_whitespace_and_comments(bytes, after_keyword);
            if reference_start < bytes.len() && matches!(bytes[reference_start], b'"' | b'\'') {
                let (end, value_start, value_end, escaped) = parse_css_quoted_string(css, reference_start)?;
                if !escaped {
                    if let Some(resolved) = rewritten_css_reference(&css[value_start..value_end], &base)? {
                        rewritten.push_str(&css[copied..value_start]);
                        rewritten.push_str(&escape_css_quoted_string(&resolved));
                        copied = value_end;
                    }
                } else {
                    return None;
                }
                cursor = end;
                continue;
            }
            cursor = after_keyword;
            continue;
        }
        if starts_with_ascii_case(bytes, cursor, "url")
            && bytes.get(cursor + 3) == Some(&b'(')
            && (cursor == 0 || !css_identifier_byte(bytes[cursor - 1]))
        {
            let reference = parse_css_url_reference(css, cursor)?;
            if reference.escaped {
                return None;
            }
            if let Some(resolved) = rewritten_css_reference(&css[reference.value_start..reference.value_end], &base)? {
                let resolved = escape_css_quoted_string(&resolved);
                if reference.quoted {
                    rewritten.push_str(&css[copied..reference.value_start]);
                    rewritten.push_str(&resolved);
                    copied = reference.value_end;
                } else {
                    rewritten.push_str(&css[copied..cursor]);
                    rewritten.push_str("url(\"");
                    rewritten.push_str(&resolved);
                    rewritten.push_str("\")");
                    copied = reference.end;
                }
            }
            cursor = reference.end;
            continue;
        }
        cursor += 1;
    }
    rewritten.push_str(&css[copied..]);
    Some(rewritten)
}

/// The exact HTML document written for the isolated Edge print preview.
#[cfg(any(windows, test))]
fn preview_page_html(
    preview: &khitmee_erp::views::PrintHtmlAndStyle,
    origin: &str,
    size: &str,
    fetch: &impl Fn(&str) -> Option<Vec<u8>>,
) -> String {
    let style = escape_style_end_tags(&inline_private_resources(&preview.style, origin, fetch));
    let with_styles = inline_public_stylesheets(&preview.html, origin, fetch);
    let body = inline_private_resources(&with_styles, origin, fetch);
    format!(
        r#"<!DOCTYPE html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline' {origin}; img-src data: {origin}; font-src data: {origin}; base-uri {origin}">
<base href="{origin}/"><style>{style}
@page {{ {size}margin: 12mm; }}
html,body {{ margin: 0; background: white; }}
.print-format {{ padding: 0 !important; margin: 0 !important; max-width: none !important; }}
</style>{body}"#,
    )
}

/// Desk's print-format HTML links the public print bundle for its row/column layout and
/// theme variables. Edge loads this file from an isolated profile, so embed those same-origin
/// stylesheets with the authenticated client instead of depending on a second network render.
#[cfg(any(windows, test))]
fn is_safe_erp_resource_path(path: &str, allowed_prefixes: &[&str], require_css: bool) -> bool {
    let base = path.split('#').next().unwrap_or(path);
    let route = base.split('?').next().unwrap_or(base);
    if !allowed_prefixes.iter().any(|prefix| route.starts_with(prefix)) {
        return false;
    }
    if route.contains('\0') || route.contains('\\') {
        return false;
    }
    let lower = base.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") || lower.contains("%00") {
        return false;
    }
    if route.split('/').any(|segment| segment == ".." || segment == ".") {
        return false;
    }
    if require_css && !route.to_ascii_lowercase().ends_with(".css") {
        return false;
    }
    true
}

fn inline_public_stylesheets(html: &str, origin: &str, fetch: &impl Fn(&str) -> Option<Vec<u8>>) -> String {
    const MAX_STYLESHEETS: usize = 12;
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let link_re = regex::Regex::new(r#"(?is)<link\b[^>]*\brel\s*=\s*["']stylesheet["'][^>]*>"#)
        .expect("static stylesheet link pattern");
    let mut cache: Vec<(String, Option<String>)> = Vec::new();
    link_re
        .replace_all(html, |captures: &regex::Captures| {
            let tag = captures[0].to_owned();
            let Some(href) = html_attribute(&tag, "href") else {
                return tag;
            };
            let media = active_media_condition(html_attribute(&tag, "media"));
            let path = if let Some(path) = href.strip_prefix(origin) {
                path
            } else if href.starts_with('/') {
                href.as_str()
            } else {
                return tag;
            };
            if !is_safe_erp_resource_path(path, &["/assets/", "/files/"], true) {
                return tag;
            }
            let path = path.split('#').next().unwrap_or(path).to_owned();
            let cache_index = if let Some(index) = cache.iter().position(|(seen, _)| seen == &path) {
                index
            } else {
                let stylesheet_url = format!("{origin}{path}");
                let rewritten = (cache.len() < MAX_STYLESHEETS)
                    .then(|| fetch(&path))
                    .flatten()
                    .filter(|bytes| bytes.len() <= MAX_BYTES)
                    .and_then(|bytes| rewrite_css_resource_urls(&String::from_utf8_lossy(&bytes), &stylesheet_url));
                cache.push((path.clone(), rewritten));
                cache.len() - 1
            };
            let Some(css) = cache[cache_index].1.as_deref() else {
                return tag;
            };
            let media_attribute = media
                .as_deref()
                .map(|condition| format!(" media=\"{}\"", escape_html_attribute(condition)))
                .unwrap_or_default();
            let css = escape_style_end_tags(&condition_stylesheet_for_media(css, media.as_deref()));
            format!(
                "<style{media_attribute} data-inlined-print-stylesheet=\"{}\">{css}</style>",
                escape_html_attribute(&path),
            )
        })
        .into_owned()
}

/// The isolated Edge profile has no ERPNext session, so `/private/files/` resources (for
/// example a letterhead image) are fetched with the signed-in client and embedded as data
/// URIs. Public resources still load from the ERP origin allowed by the CSP.
#[cfg(any(windows, test))]
fn inline_private_resources(text: &str, origin: &str, fetch: &impl Fn(&str) -> Option<Vec<u8>>) -> String {
    const MAX_RESOURCES: usize = 20;
    const MAX_BYTES: usize = 8 * 1024 * 1024;
    let pattern = regex::Regex::new(&format!(
        r#"(?:{})?(/private/files/[^"'()\s<>]+)"#,
        regex::escape(origin),
    ))
    .expect("static private file pattern");
    let mut cache: Vec<(String, Option<String>)> = Vec::new();
    pattern
        .replace_all(text, |captures: &regex::Captures| {
            let path = captures[1].to_owned();
            if !is_safe_erp_resource_path(&path, &["/private/files/"], false) {
                return captures[0].to_owned();
            }
            if let Some((_, uri)) = cache.iter().find(|(seen, _)| seen == &path) {
                return uri.clone().unwrap_or_else(|| captures[0].to_owned());
            }
            let uri = (cache.len() < MAX_RESOURCES)
                .then(|| fetch(&path))
                .flatten()
                .filter(|bytes| bytes.len() <= MAX_BYTES)
                .map(|bytes| format!("data:{};base64,{}", mime_for(&path), base64_encode(&bytes)));
            cache.push((path, uri.clone()));
            uri.unwrap_or_else(|| captures[0].to_owned())
        })
        .into_owned()
}

#[cfg(any(windows, test))]
fn mime_for(path: &str) -> &'static str {
    let lower = path.split(['?', '#']).next().unwrap_or(path).to_ascii_lowercase();
    match lower.rsplit('.').next().unwrap_or_default() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        _ => "application/octet-stream",
    }
}

#[cfg(any(windows, test))]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_keeps_the_format_page_size_or_uses_print_settings() {
        assert_eq!(page_size_rule("", "", "Letter", "@page { size: A5 landscape; }"), "");
        assert_eq!(page_size_rule("", "", "Letter", ".x { color: red }"), "size: Letter; ");
        assert_eq!(page_size_rule("Default", "Default", "", ""), "size: A4; ");
        assert_eq!(page_size_rule("A3", "", "Letter", "@page { size: A5; }"), "size: A3; ");
        assert_eq!(page_size_rule("", "Landscape", "Letter", ""), "size: Letter landscape; ");
    }

    #[test]
    fn sales_invoice_classic_print_loads_desk_layout_and_border_styles() {
        let embedded = ".print-format-doc .child-table--bordered .table th,.print-format-doc .child-table--bordered .table td{border-right:1px solid var(--gray-300)!important}";
        let html = format!(r#"
<!DOCTYPE html><html><head>
<link type="text/css" rel="stylesheet" href="/assets/frappe/dist/css/print_format.bundle.abc123.css">
<style>{embedded}</style>
</head><body class="print-format-doc">
<div class="section-columns row" style="gap:20px">
  <div class="column col" style="flex: 53 1 0%"><div>Billed To</div></div>
  <div class="column col" style="flex: 44 1 0%">
    <div class="field left-right field-justify-space-between"><div class="label">Posting Date</div><div class="value">2026-12-01</div></div>
    <div class="field left-right field-justify-space-between"><div class="label">Payment Due Date</div><div class="value">2026-12-31</div></div>
  </div>
</div>
<div class="child-table child-table--bordered"><table class="table"><thead><tr><th>Item</th><th>Qty</th></tr></thead></table></div>
</body></html>
"#);
        let bundle = br#":root{--gray-300:#d1d8dd;--right-arrow-svg:url("data: image/svg+xml;utf8, <svg width='6' height='8' viewBox='0 0 6 8' fill='none' xmlns='http://www.w3.org/2000/svg'><path d='M1.25 7.5L4.75 4L1.25 0.5' stroke='%231F272E'/></svg>")}.row{display:flex;flex-wrap:wrap}.col{flex-basis:0;flex-grow:1;max-width:100%}.blockquote-footer:before{content:"\2014\a0"}"#;
        let preview = khitmee_erp::views::PrintHtmlAndStyle { html, style: String::new() };
        let output = preview_page_html(&preview, "http://erp.test", "size: A4; ", &|path| {
            (path == "/assets/frappe/dist/css/print_format.bundle.abc123.css").then(|| bundle.to_vec())
        });
        assert!(!output.contains("<link type=\"text/css\" rel=\"stylesheet\""));
        assert!(output.contains("data-inlined-print-stylesheet=\"/assets/frappe/dist/css/print_format.bundle.abc123.css\""));
        assert!(output.contains("style=\"flex: 44 1 0%\""));
        assert!(output.contains("field-justify-space-between"));
        assert!(output.contains(".row{display:flex"));
        assert!(output.contains("--gray-300"));
        assert!(output.contains("data: image/svg+xml;utf8"));
        assert!(output.contains(r#"content:"\2014\a0""#));
        assert!(output.contains(embedded));
        assert!(output.contains("style-src 'unsafe-inline' http://erp.test"));
    }

    #[test]
    fn print_css_cannot_close_its_style_tag_or_fetch_another_origin() {
        let html = r##"
<link rel="stylesheet" href="/assets/frappe/dist/css/print_format.bundle.abc123.css">
<link rel="stylesheet" href="http://erp.test/files/custom-print.css">
<link rel="stylesheet" href="https://evil.example/assets/frappe/dist/css/print_format.bundle.abc123.css">
<link rel="stylesheet" href="/not-allowed/custom.css">
"##;
        let fetched = std::cell::RefCell::new(Vec::new());
        let preview = khitmee_erp::views::PrintHtmlAndStyle {
            html: html.into(),
            style: r#".x::after{content:"</STYLE><script>alert(1)</script>"}"#.into(),
        };
        let output = preview_page_html(&preview, "http://erp.test", "", &|path| {
            fetched.borrow_mut().push(path.to_owned());
            Some(br#".x{content:"</style><script>alert(2)</script>"}"#.to_vec())
        });

        assert_eq!(
            fetched.borrow().as_slice(),
            [
                "/assets/frappe/dist/css/print_format.bundle.abc123.css",
                "/files/custom-print.css",
            ]
        );
        assert!(output.contains("href=\"https://evil.example/assets/frappe/dist/css/print_format.bundle.abc123.css\""));
        assert!(output.contains("href=\"/not-allowed/custom.css\""));
        assert!(!output.contains("</STYLE><script>"));
        assert!(!output.contains("</style><script>"));
        assert!(output.contains("<\\/STYLE><script>"));
        assert!(output.contains("<\\/style><script>"));
    }

    #[test]
    fn inlined_stylesheet_rewrites_relative_resources_against_the_stylesheet_url() {
        let html = r#"<link rel="stylesheet" href="/assets/custom/css/print.css">"#;
        let css = br##"/* url(../comment.png) is not a reference */
@import "../nested/imports.css";
@IMPORT '../single/single.css' layer;
@import url(./more.css) screen;
@font-face {
    font-family: "Invoice";
    src: url("../fonts/invoice.woff2") format("woff2");
}
.banner {
    background: url( images/banner.png );
    content: "url(../literal.png)";
}
.single-quote { background: url('../images/single.png'); }
.modified-url { background: url("../images/modified.png" cross-origin(anonymous) referrer-policy(no-referrer)); }
.keep-root { background: url(/assets/shared/root.png); }
.keep-absolute { background: url("https://cdn.example.com/x.png"); }
.keep-protocol { background: url("//cdn.example.com/x.png"); }
.keep-data { background: url(data:image/png;base64,abc); }
.keep-fragment { mask: url("#icon"); }
"##;
        let output = inline_public_stylesheets(html, "http://erp.test", &|path| {
            (path == "/assets/custom/css/print.css").then(|| css.to_vec())
        });

        assert!(!output.contains("<link rel=\"stylesheet\""));
        assert!(output.contains(r#"@import "http://erp.test/assets/custom/nested/imports.css";"#));
        assert!(output.contains(r#"@IMPORT 'http://erp.test/assets/custom/single/single.css' layer;"#));
        assert!(output.contains(r#"@import url("http://erp.test/assets/custom/css/more.css") screen;"#));
        assert!(output.contains(r#"url("http://erp.test/assets/custom/fonts/invoice.woff2") format("woff2")"#));
        assert!(output.contains(r#"background: url("http://erp.test/assets/custom/css/images/banner.png");"#));
        assert!(output.contains(r#"url('http://erp.test/assets/custom/images/single.png')"#));
        assert!(output.contains(
            r#"url("http://erp.test/assets/custom/images/modified.png" cross-origin(anonymous) referrer-policy(no-referrer))"#
        ));
        assert!(output.contains(r#"content: "url(../literal.png)";"#));
        assert!(output.contains("/* url(../comment.png) is not a reference */"));
        assert!(output.contains("url(/assets/shared/root.png)"));
        assert!(output.contains(r#"url("https://cdn.example.com/x.png")"#));
        assert!(output.contains(r#"url("//cdn.example.com/x.png")"#));
        assert!(output.contains("url(data:image/png;base64,abc)"));
        assert!(output.contains(r##"url("#icon")"##));
    }

    #[test]
    fn stylesheet_with_an_escaped_relative_url_is_left_linked_when_rewriting_is_not_safe() {
        let html = r#"<link rel="stylesheet" href="/assets/custom/css/print.css">"#;
        let css = br#".icon{background:url(../fonts/invoice\.woff2)}"#;
        let output = inline_public_stylesheets(html, "http://erp.test", &|path| {
            (path == "/assets/custom/css/print.css").then(|| css.to_vec())
        });

        assert!(output.contains(r#"href="/assets/custom/css/print.css""#));
        assert!(!output.contains("data-inlined-print-stylesheet"));
    }

    #[test]
    fn stylesheet_media_conditions_survive_inlining_and_cache_reuse() {
        let html = r#"
<link rel="stylesheet" media="screen" href="/assets/css/shared.css">
<link media="only screen and (min-width: 600px)" rel="stylesheet" href="/assets/css/shared.css">
<link rel="stylesheet" media=print href="/assets/css/print-only.css">
<link rel="stylesheet" media="all" href="/assets/css/all.css">
<link rel="stylesheet" href="/assets/css/default.css">
"#;
        let fetched = std::cell::RefCell::new(Vec::new());
        let output = inline_public_stylesheets(html, "http://erp.test", &|path| {
            fetched.borrow_mut().push(path.to_owned());
            match path {
                "/assets/css/shared.css" => Some(br#".shared{color:red}"#.to_vec()),
                "/assets/css/print-only.css" => Some(br#".print-only{color:black}"#.to_vec()),
                "/assets/css/all.css" => Some(br#".all{color:green}"#.to_vec()),
                "/assets/css/default.css" => Some(br#".default{color:blue}"#.to_vec()),
                _ => None,
            }
        });

        assert_eq!(
            fetched.borrow().as_slice(),
            [
                "/assets/css/shared.css",
                "/assets/css/print-only.css",
                "/assets/css/all.css",
                "/assets/css/default.css",
            ]
        );
        assert!(output.contains(
            "<style media=\"screen\" data-inlined-print-stylesheet=\"/assets/css/shared.css\">@media screen {"
        ));
        assert!(output.contains(
            "<style media=\"only screen and (min-width: 600px)\" data-inlined-print-stylesheet=\"/assets/css/shared.css\">@media only screen and (min-width: 600px) {"
        ));
        assert!(output.contains(
            "<style media=\"print\" data-inlined-print-stylesheet=\"/assets/css/print-only.css\">@media print {"
        ));
        assert!(output.contains("<style data-inlined-print-stylesheet=\"/assets/css/all.css\">.all{color:green}</style>"));
        assert!(output.contains("<style data-inlined-print-stylesheet=\"/assets/css/default.css\">.default{color:blue}</style>"));
        assert!(!output.contains("<style data-inlined-print-stylesheet=\"/assets/css/shared.css\">.shared"));
        assert_eq!(output.matches(".shared{color:red}").count(), 2);
    }

    #[test]
    fn private_files_are_embedded_and_public_ones_untouched() {
        let html = r#"<img src="/private/files/head.png"><img src="http://erp.local/private/files/head.png"><img src="/files/logo.png">"#;
        let out = inline_private_resources(html, "http://erp.local", &|path: &str| {
            (path == "/private/files/head.png").then(|| b"abc".to_vec())
        });
        assert_eq!(out.matches("data:image/png;base64,YWJj").count(), 2);
        assert!(out.contains(r#"src="/files/logo.png""#));
        let missing = inline_private_resources(r#"<img src="/private/files/x.jpg">"#, "http://erp.local", &|_: &str| None);
        assert!(missing.contains("/private/files/x.jpg"));
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (input, expected) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64_encode(input.as_bytes()), expected);
        }
    }

    #[test]
    fn resource_inlining_blocks_path_traversal_and_non_css_stylesheets() {
        assert!(!is_safe_erp_resource_path("/assets/../api/method/x.css", &["/assets/", "/files/"], true));
        assert!(!is_safe_erp_resource_path("/assets/%2e%2e/secret.css", &["/assets/", "/files/"], true));
        assert!(!is_safe_erp_resource_path("/assets/secret.js", &["/assets/", "/files/"], true));
        assert!(is_safe_erp_resource_path("/assets/css/print.css?v=1", &["/assets/", "/files/"], true));
        assert!(!is_safe_erp_resource_path("/private/files/../site_config.json", &["/private/files/"], false));
        assert!(is_safe_erp_resource_path("/private/files/logo.png", &["/private/files/"], false));
    }
}