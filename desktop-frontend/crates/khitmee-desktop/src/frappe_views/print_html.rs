//! Windows fallback for sites that can render a print format as HTML but cannot export it as PDF.
#![cfg_attr(not(windows), allow(dead_code))]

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

const PAPER_SIZES: &[&str] = &["A3", "A4", "A5", "Letter", "Legal", "Tabloid"];

/// The `size` declaration for the wrapper's `@page` rule. An explicit choice wins. With both
/// left at "Default", the print format's own `@page size` is kept, else the site's Print
/// Settings page size applies (Edge would otherwise use its locale default).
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

fn style_sets_page_size(style: &str) -> bool {
    let lower = style.to_ascii_lowercase();
    lower.match_indices("@page").any(|(at, _)| {
        lower[at..].split('}').next().is_some_and(|block| block.contains("size"))
    })
}

fn escape_style_end_tags(css: &str) -> String {
    let style_end_re = regex::Regex::new(r"(?i)</style").expect("static style end pattern");
    style_end_re
        .replace_all(css, |captures: &regex::Captures| format!("<\\{}", &captures[0][1..]))
        .into_owned()
}

/// The exact HTML document written for the isolated Edge print preview.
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
fn inline_public_stylesheets(html: &str, origin: &str, fetch: &impl Fn(&str) -> Option<Vec<u8>>) -> String {
    const MAX_STYLESHEETS: usize = 12;
    const MAX_BYTES: usize = 2 * 1024 * 1024;
    let link_re = regex::Regex::new(r#"(?is)<link\b[^>]*\brel\s*=\s*["']stylesheet["'][^>]*>"#)
        .expect("static stylesheet link pattern");
    let href_re = regex::Regex::new(r#"(?is)\bhref\s*=\s*["']([^"']+)["']"#)
        .expect("static stylesheet href pattern");
    let mut cache: Vec<(String, Option<String>)> = Vec::new();
    link_re
        .replace_all(html, |captures: &regex::Captures| {
            let tag = captures[0].to_owned();
            let Some(href) = href_re.captures(&tag).map(|capture| capture[1].replace("&amp;", "&")) else {
                return tag;
            };
            let path = if let Some(path) = href.strip_prefix(origin) {
                path
            } else if href.starts_with('/') {
                href.as_str()
            } else {
                return tag;
            };
            if !path.starts_with("/assets/") && !path.starts_with("/files/") {
                return tag;
            }
            let path = path.split('#').next().unwrap_or(path).to_owned();
            if let Some((_, replacement)) = cache.iter().find(|(seen, _)| seen == &path) {
                return replacement.clone().unwrap_or(tag);
            }
            let replacement = (cache.len() < MAX_STYLESHEETS)
                .then(|| fetch(&path))
                .flatten()
                .filter(|bytes| bytes.len() <= MAX_BYTES)
                .map(|bytes| {
                    let css = String::from_utf8_lossy(&bytes);
                    let css = escape_style_end_tags(&css);
                    format!("<style data-inlined-print-stylesheet=\"{path}\">{css}</style>")
                });
            cache.push((path, replacement.clone()));
            replacement.unwrap_or(tag)
        })
        .into_owned()
}

/// The isolated Edge profile has no ERPNext session, so `/private/files/` resources (for
/// example a letterhead image) are fetched with the signed-in client and embedded as data
/// URIs. Public resources still load from the ERP origin allowed by the CSP.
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
        let bundle = br#":root{--gray-300:#d1d8dd}.row{display:flex;flex-wrap:wrap}.col{flex-basis:0;flex-grow:1;max-width:100%}"#;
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
}