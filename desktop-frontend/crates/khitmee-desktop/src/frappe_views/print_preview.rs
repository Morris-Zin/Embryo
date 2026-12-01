use crate::frappe_views::windows_print::{
    default_export_dir, default_pdf_filename, print_pdf_windows, save_pdf_to_path,
    PrintDispatchOutcome,
};
use khitmee_erp::views::{LetterHeadInfo, PrintFormatInfo, PrintHtmlAndStyle};
use khitmee_erp::ErpClient;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintBlockViewModel {
    pub kind: String,
    pub label: String,
    pub text: String,
    pub secondary: String,
    pub col1: String,
    pub col2: String,
    pub col3: String,
    pub col4: String,
}

impl PrintBlockViewModel {
    pub fn letterhead(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            kind: "letterhead".to_owned(),
            label: String::new(),
            text: title.into(),
            secondary: subtitle.into(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn heading(title: impl Into<String>, secondary: impl Into<String>) -> Self {
        Self {
            kind: "heading".to_owned(),
            label: String::new(),
            text: title.into(),
            secondary: secondary.into(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn subheading(title: impl Into<String>) -> Self {
        Self {
            kind: "subheading".to_owned(),
            label: String::new(),
            text: title.into(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn meta_row(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            kind: "meta-row".to_owned(),
            label: label.into(),
            text: value.into(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn table_header(cols: &[String]) -> Self {
        Self {
            kind: "table-header".to_owned(),
            label: String::new(),
            text: String::new(),
            secondary: String::new(),
            col1: cols.first().cloned().unwrap_or_default(),
            col2: cols.get(1).cloned().unwrap_or_default(),
            col3: cols.get(2).cloned().unwrap_or_default(),
            col4: cols.get(3).cloned().unwrap_or_default(),
        }
    }

    pub fn table_row(cols: &[String]) -> Self {
        Self {
            kind: "table-row".to_owned(),
            label: String::new(),
            text: String::new(),
            secondary: String::new(),
            col1: cols.first().cloned().unwrap_or_default(),
            col2: cols.get(1).cloned().unwrap_or_default(),
            col3: cols.get(2).cloned().unwrap_or_default(),
            col4: cols.get(3).cloned().unwrap_or_default(),
        }
    }

    pub fn total_row(label: impl Into<String>, amount: impl Into<String>) -> Self {
        Self {
            kind: "total-row".to_owned(),
            label: label.into(),
            text: amount.into(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn paragraph(text: impl Into<String>) -> Self {
        Self {
            kind: "paragraph".to_owned(),
            label: String::new(),
            text: text.into(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn divider() -> Self {
        Self {
            kind: "divider".to_owned(),
            label: String::new(),
            text: String::new(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }

    pub fn footer(text: impl Into<String>) -> Self {
        Self {
            kind: "footer".to_owned(),
            label: String::new(),
            text: text.into(),
            secondary: String::new(),
            col1: String::new(),
            col2: String::new(),
            col3: String::new(),
            col4: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintPreviewState {
    pub doctype: String,
    pub document_name: String,
    pub print_formats: Vec<PrintFormatInfo>,
    pub active_print_format: String,
    pub include_letterhead: bool,
    pub letterheads: Vec<LetterHeadInfo>,
    pub active_letterhead: String,
    pub raw_html: String,
    pub raw_style: String,
    pub preview_blocks: Vec<PrintBlockViewModel>,
    pub last_saved_pdf: Option<PathBuf>,
    pub status_message: String,
    pub status_is_error: bool,
    pub loading: bool,
}

impl PrintPreviewState {
    pub fn new(doctype: &str, document_name: &str) -> Self {
        Self {
            doctype: doctype.to_owned(),
            document_name: document_name.to_owned(),
            print_formats: vec![PrintFormatInfo {
                name: "Standard".to_owned(),
                standard: true,
                default_print_language: None,
            }],
            active_print_format: "Standard".to_owned(),
            include_letterhead: true,
            letterheads: Vec::new(),
            active_letterhead: String::new(),
            raw_html: String::new(),
            raw_style: String::new(),
            preview_blocks: Vec::new(),
            last_saved_pdf: None,
            status_message: String::new(),
            status_is_error: false,
            loading: false,
        }
    }

    pub fn load_from_erp(&mut self, client: &ErpClient) -> Result<(), String> {
        self.loading = true;
        if let Ok(formats) = client.list_print_formats(&self.doctype) {
            if !formats.is_empty() {
                if !formats.iter().any(|f| f.name == self.active_print_format) {
                    self.active_print_format = formats[0].name.clone();
                }
                self.print_formats = formats;
            }
        }
        if let Ok(letterheads) = client.list_letter_heads() {
            if self.active_letterhead.is_empty() {
                if let Some(default_lh) = letterheads
                    .iter()
                    .find(|lh| lh.is_default)
                    .or_else(|| letterheads.first())
                {
                    self.active_letterhead = default_lh.name.clone();
                }
            }
            self.letterheads = letterheads;
        }
        self.refresh_preview(client)
    }

    pub fn refresh_preview(&mut self, client: &ErpClient) -> Result<(), String> {
        self.loading = true;
        let format = if self.active_print_format.is_empty() {
            None
        } else {
            Some(self.active_print_format.as_str())
        };
        let letterhead = if self.include_letterhead && !self.active_letterhead.is_empty() {
            Some(self.active_letterhead.as_str())
        } else {
            None
        };

        let rendered: PrintHtmlAndStyle = client
            .get_print_html_and_style(
                &self.doctype,
                &self.document_name,
                format,
                !self.include_letterhead,
                letterhead,
            )
            .map_err(|err| {
                self.loading = false;
                self.status_is_error = true;
                self.status_message = format!("Print preview failed: {err}");
                self.status_message.clone()
            })?;

        self.raw_html = rendered.html.clone();
        self.raw_style = rendered.style;
        let mut blocks = parse_print_html_to_blocks(
            &rendered.html,
            &self.doctype,
            &self.document_name,
            if self.include_letterhead {
                letterhead
            } else {
                None
            },
        );
        if blocks.is_empty() {
            blocks.push(PrintBlockViewModel::heading(
                &self.doctype,
                &self.document_name,
            ));
            blocks.push(PrintBlockViewModel::paragraph(
                "No printable content returned by ERPNext for this format.",
            ));
        }
        self.preview_blocks = blocks;
        self.loading = false;
        self.status_is_error = false;
        self.status_message = format!(
            "Format: {} · Letterhead: {}",
            self.active_print_format,
            if self.include_letterhead { "On" } else { "Off" }
        );
        Ok(())
    }

    pub fn save_pdf_to(&mut self, client: &ErpClient, target_path: Option<&Path>) -> Result<PathBuf, String> {
        let format = if self.active_print_format.is_empty() {
            None
        } else {
            Some(self.active_print_format.as_str())
        };
        let letterhead = if self.include_letterhead && !self.active_letterhead.is_empty() {
            Some(self.active_letterhead.as_str())
        } else {
            None
        };
        let pdf_bytes = client
            .download_print_pdf(
                &self.doctype,
                &self.document_name,
                format,
                !self.include_letterhead,
                letterhead,
            )
            .map_err(|err| {
                self.status_is_error = true;
                self.status_message = format!("PDF download failed: {err}");
                self.status_message.clone()
            })?;

        let output_path = target_path.map(Path::to_path_buf).unwrap_or_else(|| {
            default_export_dir().join(default_pdf_filename(&self.doctype, &self.document_name))
        });
        let saved = save_pdf_to_path(&pdf_bytes, &output_path).map_err(|err| {
            self.status_is_error = true;
            self.status_message = err.clone();
            err
        })?;
        self.last_saved_pdf = Some(saved.clone());
        self.status_is_error = false;
        self.status_message = format!("Saved PDF to {}", saved.display());
        Ok(saved)
    }

    pub fn print_to_windows_printer(
        &mut self,
        client: &ErpClient,
        printer_name: Option<&str>,
    ) -> Result<PrintDispatchOutcome, String> {
        let pdf_path = self.save_pdf_to(client, None)?;
        let outcome = print_pdf_windows(&pdf_path, printer_name).map_err(|err| {
            self.status_is_error = true;
            self.status_message = err.clone();
            err
        })?;
        self.status_is_error = false;
        self.status_message = outcome.summary.clone();
        Ok(outcome)
    }
}

pub fn parse_print_html_to_blocks(
    html: &str,
    doctype: &str,
    document_name: &str,
    letterhead_name: Option<&str>,
) -> Vec<PrintBlockViewModel> {
    let mut blocks = Vec::new();
    if let Some(lh) = letterhead_name.filter(|s| !s.trim().is_empty()) {
        blocks.push(PrintBlockViewModel::letterhead(
            lh,
            format!("{doctype} · {document_name}"),
        ));
    }

    let cleaned = strip_style_and_script(html);
    if cleaned.trim().is_empty() {
        return blocks;
    }

    // Extract tables first in document order by splitting on <table>...</table> blocks.
    let table_re = Regex::new(r"(?is)<table\b[^>]*>(.*?)</table>").expect("valid table regex");
    let mut cursor = 0usize;
    for cap in table_re.captures_iter(&cleaned) {
        let m = cap.get(0).unwrap();
        let before = &cleaned[cursor..m.start()];
        append_non_table_blocks(before, &mut blocks);
        append_table_blocks(&cap[1], &mut blocks);
        cursor = m.end();
    }
    if cursor < cleaned.len() {
        append_non_table_blocks(&cleaned[cursor..], &mut blocks);
    }

    // Ensure a document heading exists at the top if HTML didn't include one.
    let has_heading = blocks.iter().any(|b| b.kind == "heading");
    if !has_heading {
        let insert_idx = usize::from(letterhead_name.is_some());
        blocks.insert(
            insert_idx.min(blocks.len()),
            PrintBlockViewModel::heading(doctype, document_name),
        );
    }

    blocks
}

fn strip_style_and_script(html: &str) -> String {
    let style_re = Regex::new(r"(?is)<style\b[^>]*>.*?</style>").expect("valid style regex");
    let script_re = Regex::new(r"(?is)<script\b[^>]*>.*?</script>").expect("valid script regex");
    let no_style = style_re.replace_all(html, "");
    script_re.replace_all(&no_style, "").into_owned()
}

fn append_non_table_blocks(fragment: &str, blocks: &mut Vec<PrintBlockViewModel>) {
    let block_re = Regex::new(
        r"(?is)<(h1|h2|h3|h4|p|div|li|hr)\b[^>]*>(.*?)</(?:h1|h2|h3|h4|p|div|li)>|<hr\b[^>]*/?>",
    )
    .expect("valid block regex");

    let mut matched_any = false;
    for cap in block_re.captures_iter(fragment) {
        matched_any = true;
        let Some(tag_match) = cap.get(1) else {
            blocks.push(PrintBlockViewModel::divider());
            continue;
        };
        let tag = tag_match.as_str().to_ascii_lowercase();
        let inner = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        // Skip wrapper divs that contain nested block tags to avoid duplicating text.
        if tag == "div"
            && (inner.contains("<div")
                || inner.contains("<h1")
                || inner.contains("<h2")
                || inner.contains("<h3")
                || inner.contains("<p"))
        {
            append_non_table_blocks(inner, blocks);
            continue;
        }
        let text = clean_html_text(inner);
        if text.is_empty() {
            continue;
        }
        match tag.as_str() {
            "h1" | "h2" => blocks.push(PrintBlockViewModel::heading(text, "")),
            "h3" | "h4" => blocks.push(PrintBlockViewModel::subheading(text)),
            _ => {
                if let Some((label, value)) = split_meta_pair(&text) {
                    if is_total_label(label) {
                        blocks.push(PrintBlockViewModel::total_row(label, value));
                    } else {
                        blocks.push(PrintBlockViewModel::meta_row(label, value));
                    }
                } else {
                    blocks.push(PrintBlockViewModel::paragraph(text));
                }
            }
        }
    }

    if !matched_any {
        let plain = clean_html_text(fragment);
        if !plain.is_empty() {
            blocks.push(PrintBlockViewModel::paragraph(plain));
        }
    }
}

fn append_table_blocks(table_inner: &str, blocks: &mut Vec<PrintBlockViewModel>) {
    let tr_re = Regex::new(r"(?is)<tr\b[^>]*>(.*?)</tr>").expect("valid tr regex");
    let cell_re = Regex::new(r"(?is)<(th|td)\b[^>]*>(.*?)</(?:th|td)>").expect("valid cell regex");

    for row_cap in tr_re.captures_iter(table_inner) {
        let row_html = &row_cap[1];
        let mut is_header = false;
        let mut cells = Vec::new();
        for cell_cap in cell_re.captures_iter(row_html) {
            if cell_cap[1].eq_ignore_ascii_case("th") {
                is_header = true;
            }
            cells.push(clean_html_text(&cell_cap[2]));
        }
        if cells.iter().all(|c| c.is_empty()) {
            continue;
        }
        if is_header {
            blocks.push(PrintBlockViewModel::table_header(&cells));
        } else if cells.len() == 2 && is_total_label(&cells[0]) {
            blocks.push(PrintBlockViewModel::total_row(&cells[0], &cells[1]));
        } else {
            blocks.push(PrintBlockViewModel::table_row(&cells));
        }
    }
}

fn split_meta_pair(text: &str) -> Option<(&str, &str)> {
    let (left, right) = text.split_once(':')?;
    let label = left.trim();
    let value = right.trim();
    if label.is_empty() || value.is_empty() || label.len() > 42 {
        return None;
    }
    Some((label, value))
}

fn is_total_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.contains("grand total")
        || lower.contains("net total")
        || lower == "total"
        || lower.contains("outstanding")
}

pub fn clean_html_text(raw: &str) -> String {
    let tag_re = Regex::new(r"(?is)<[^>]+>").expect("valid tag regex");
    let stripped = tag_re.replace_all(raw, " ");
    let decoded = stripped
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    decoded
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frappe_print_html_into_native_structured_blocks() {
        let html = r#"
            <style>.print-format { font-size: 12px; }</style>
            <div class="print-heading"><h2>Sales Invoice</h2></div>
            <p>Customer: Acme Trading</p>
            <p>Posting Date: 2026-12-01</p>
            <table>
                <tr><th>Item</th><th>Qty</th><th>Rate</th><th>Amount</th></tr>
                <tr><td>Widget A</td><td>2</td><td>150.00</td><td>300.00</td></tr>
            </table>
            <p>Grand Total: 300.00</p>
        "#;
        let blocks = parse_print_html_to_blocks(
            html,
            "Sales Invoice",
            "ACC-SINV-001",
            Some("Khitmee Main"),
        );

        assert_eq!(blocks[0].kind, "letterhead");
        assert_eq!(blocks[0].text, "Khitmee Main");
        assert!(blocks.iter().any(|b| b.kind == "heading" && b.text == "Sales Invoice"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == "meta-row" && b.label == "Customer" && b.text == "Acme Trading"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == "table-header" && b.col1 == "Item" && b.col4 == "Amount"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == "table-row" && b.col1 == "Widget A" && b.col4 == "300.00"));
        assert!(blocks
            .iter()
            .any(|b| b.kind == "total-row" && b.label == "Grand Total" && b.text == "300.00"));
    }
}
