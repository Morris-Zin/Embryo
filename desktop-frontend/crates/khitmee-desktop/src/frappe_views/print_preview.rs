//! Print view (`/app/print/<doctype>/<name>`), see `ORACLE.md` section 4.

use crate::frappe_views::tidy_error;
use crate::frappe_views::print_layout::{parse_print_html_to_blocks, PrintBlockViewModel};
use crate::frappe_views::windows_print::{
    default_export_dir, default_pdf_filename, print_pdf_windows, save_pdf_to_path,
    PrintDispatchOutcome,
};
use khitmee_erp::views::{retry_when_busy, LetterHeadInfo, PrintFormatInfo};
use khitmee_erp::ErpClient;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const STANDARD: &str = "Standard";
pub const NO_LETTERHEAD: &str = "No Letterhead";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrintPreviewState {
    pub doctype: String,
    pub document_name: String,
    pub print_formats: Vec<PrintFormatInfo>,
    /// Empty until a format is chosen: the DocType's default then applies.
    pub active_print_format: String,
    pub include_letterhead: bool,
    pub letterheads: Vec<LetterHeadInfo>,
    pub active_letterhead: String,
    /// Page breadcrumb, e.g. `Sales Invoice / Khit Customer 0006 / Print`.
    pub breadcrumb: String,
    pub language: String,
    pub preview_blocks: Vec<PrintBlockViewModel>,
    pub last_saved_pdf: Option<PathBuf>,
    pub status_message: String,
    pub status_is_error: bool,
    pub loading: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Most recently modified submitted document, else the most recent of any state.
fn latest_printable(client: &ErpClient, doctype: &str) -> Result<Option<String>, String> {
    for filters in [json!([[doctype, "docstatus", "=", 1]]), json!([])] {
        let rows = retry_when_busy(|| {
            client.document_list_raw(
                doctype,
                &["modified".to_owned()],
                filters.clone(),
                0,
                1,
                &format!("`tab{doctype}`.`modified` desc"),
            )
        })
        .map_err(|err| err.to_string())?;
        if let Some(name) = first_name(&rows) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// `name` of the first row of a compressed `reportview.get` reply.
fn first_name(rows: &Value) -> Option<String> {
    let column = rows.get("keys")?.as_array()?.iter().position(|key| {
        key.as_str()
            .is_some_and(|key| key.trim_matches('`') == "name" || key.ends_with(".`name`"))
    })?;
    rows.get("values")?
        .get(0)?
        .get(column)?
        .as_str()
        .map(str::to_owned)
}

/// The web's format list: `Standard` plus the enabled non-raw formats, with the
/// DocType's default first.
pub fn ordered_formats(formats: Vec<PrintFormatInfo>, default: &str) -> Vec<PrintFormatInfo> {
    let mut formats: Vec<PrintFormatInfo> =
        formats.into_iter().filter(|format| !format.raw).collect();
    if let Some(position) = formats.iter().position(|format| format.name == default) {
        if default != STANDARD {
            let chosen = formats.remove(position);
            formats.insert(0, chosen);
        }
    }
    formats
}

/// The document's letter head when enabled, else the default one, else none.
pub fn default_letterhead(letterheads: &[LetterHeadInfo], document: &str) -> String {
    letterheads
        .iter()
        .find(|head| head.name == document)
        .or_else(|| letterheads.iter().find(|head| head.is_default))
        .map(|head| head.name.clone())
        .unwrap_or_else(|| NO_LETTERHEAD.to_owned())
}

impl PrintPreviewState {
    pub fn new(doctype: &str, document_name: &str) -> Self {
        Self {
            doctype: doctype.to_owned(),
            document_name: document_name.to_owned(),
            include_letterhead: true,
            breadcrumb: format!("{doctype} / Print"),
            ..Self::default()
        }
    }

    fn fail(&mut self, message: String) -> String {
        let message = tidy_error(&message);
        self.loading = false;
        self.status_is_error = true;
        self.status_message = message.clone();
        message
    }

    pub fn load_from_erp(&mut self, client: &ErpClient) -> Result<(), String> {
        if self.document_name.trim().is_empty() {
            let latest = latest_printable(client, &self.doctype)
                .map_err(|err| self.fail(format!("Could not list {}: {err}", self.doctype)))?;
            match latest {
                Some(name) => self.document_name = name,
                None => {
                    return Err(self.fail(format!("No {} documents to print.", self.doctype)));
                }
            }
        }
        let document = retry_when_busy(|| client.get_document(&self.doctype, &self.document_name))
            .map_err(|err| {
                self.fail(format!("Could not open {}: {err}", self.document_name))
            })?;
        let metadata = retry_when_busy(|| client.doctype_metadata(&self.doctype))
            .map_err(|err| self.fail(format!("Could not load {}: {err}", self.doctype)))?;
        let meta = metadata
            .get("docs")
            .and_then(Value::as_array)
            .and_then(|docs| docs.iter().find(|doc| text(doc, "name") == self.doctype))
            .cloned()
            .unwrap_or(Value::Null);
        let title = Some(text(&document, text(&meta, "title_field")))
            .filter(|title| !title.is_empty())
            .unwrap_or(&self.document_name)
            .to_owned();
        self.breadcrumb = format!("{} / {title} / Print", self.doctype);

        let default = match text(&meta, "default_print_format") {
            "" => STANDARD,
            name => name,
        };
        let formats = retry_when_busy(|| client.list_print_formats(&self.doctype))
            .map_err(|err| self.fail(format!("Could not load print formats: {err}")))?;
        self.print_formats = ordered_formats(formats, default);
        let offered = |name: &str| self.print_formats.iter().any(|format| format.name == name);
        if !offered(&self.active_print_format) {
            self.active_print_format = if offered(default) { default } else { STANDARD }.to_owned();
        }

        let mut letterheads = retry_when_busy(|| client.list_letter_heads()).unwrap_or_default();
        self.active_letterhead =
            default_letterhead(&letterheads, text(&document, "letter_head"));
        letterheads.push(LetterHeadInfo {
            name: NO_LETTERHEAD.to_owned(),
            is_default: false,
        });
        self.letterheads = letterheads;

        let format_language = self
            .format_info()
            .and_then(|format| format.default_print_language.clone())
            .unwrap_or_default();
        self.language = [text(&document, "language"), format_language.as_str()]
            .into_iter()
            .find(|language| !language.is_empty())
            .unwrap_or("en")
            .to_owned();
        self.refresh_preview(client)
    }

    fn format_info(&self) -> Option<&PrintFormatInfo> {
        self.print_formats
            .iter()
            .find(|format| format.name == self.active_print_format)
    }

    fn uses_generator(&self) -> bool {
        self.format_info().is_some_and(|format| format.builder)
    }

    fn letterhead(&self) -> Option<&str> {
        Some(self.active_letterhead.as_str())
            .filter(|name| self.include_letterhead && !name.is_empty() && *name != NO_LETTERHEAD)
    }

    /// Re-renders with the calls the web uses: `/printpreview` for builder
    /// formats, `get_html_and_style` for the others.
    pub fn refresh_preview(&mut self, client: &ErpClient) -> Result<(), String> {
        if self.document_name.is_empty() {
            return self.load_from_erp(client);
        }
        let format = if self.active_print_format.is_empty() {
            STANDARD
        } else {
            self.active_print_format.as_str()
        };
        let html = retry_when_busy(|| {
            if self.uses_generator() {
                client.get_print_preview_page(
                    &self.doctype,
                    &self.document_name,
                    format,
                    &self.language,
                    self.letterhead().unwrap_or(NO_LETTERHEAD),
                )
            } else {
                client
                    .get_print_html_and_style(
                        &self.doctype,
                        &self.document_name,
                        Some(format),
                        self.letterhead().is_none(),
                        self.letterhead(),
                    )
                    .map(|rendered| rendered.html)
            }
        });
        self.loading = false;
        match html {
            Ok(html) => {
                let mut rows = parse_print_html_to_blocks(&html);
                if rows.is_empty() {
                    rows.push(PrintBlockViewModel::new("paragraph", "No Preview Available"));
                }
                self.set_page(rows);
                self.status_is_error = false;
                self.status_message.clear();
                Ok(())
            }
            Err(err) => {
                self.set_page(Vec::new());
                Err(self.fail(format!("Print preview failed: {err}")))
            }
        }
    }

    /// The page rows, preceded by the breadcrumb row the view's header reads.
    fn set_page(&mut self, rows: Vec<PrintBlockViewModel>) {
        self.preview_blocks = std::iter::once(PrintBlockViewModel::new(
            "title",
            self.breadcrumb.clone(),
        ))
        .chain(rows)
        .collect();
    }

    pub fn save_pdf_to(
        &mut self,
        client: &ErpClient,
        target_path: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let pdf = retry_when_busy(|| {
            if self.uses_generator() {
                client.download_builder_pdf(
                    &self.doctype,
                    &self.document_name,
                    &self.active_print_format,
                    &self.language,
                    self.letterhead().unwrap_or(NO_LETTERHEAD),
                )
            } else {
                client.download_print_pdf(
                    &self.doctype,
                    &self.document_name,
                    Some(self.active_print_format.as_str()),
                    self.letterhead().is_none(),
                    self.letterhead(),
                )
            }
        })
        .map_err(|err| {
            let message = err.to_string();
            self.fail(if message.starts_with("PDF download") {
                message
            } else {
                format!("PDF download failed: {message}")
            })
        })?;

        let output = target_path.map(Path::to_path_buf).unwrap_or_else(|| {
            default_export_dir().join(default_pdf_filename(&self.doctype, &self.document_name))
        });
        let saved = save_pdf_to_path(&pdf, &output).map_err(|err| self.fail(err))?;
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
        let pdf = self.save_pdf_to(client, None)?;
        let outcome = print_pdf_windows(&pdf, printer_name).map_err(|err| self.fail(err))?;
        self.status_is_error = false;
        self.status_message = outcome.summary.clone();
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(name: &str, raw: bool) -> PrintFormatInfo {
        PrintFormatInfo {
            name: name.to_owned(),
            standard: false,
            default_print_language: None,
            builder: false,
            raw,
        }
    }

    #[test]
    fn default_format_leads_and_raw_formats_are_dropped() {
        let names: Vec<String> = ordered_formats(
            vec![
                format("Standard", false),
                format("A", false),
                format("Classic", false),
                format("Receipt", true),
            ],
            "Classic",
        )
        .into_iter()
        .map(|format| format.name)
        .collect();
        assert_eq!(names, ["Classic", "Standard", "A"]);
    }

    #[test]
    fn reads_the_first_name_of_a_report_view_reply() {
        let rows = json!({"keys": ["modified", "name"], "values": [["2026-12-01", "SI-9"]]});
        assert_eq!(first_name(&rows).as_deref(), Some("SI-9"));
        assert_eq!(first_name(&json!([])), None);
        assert_eq!(first_name(&json!({"keys": ["name"], "values": []})), None);
    }

    #[test]
    fn letterhead_follows_the_document_then_the_default() {
        let heads = [
            LetterHeadInfo {
                name: "Plain".to_owned(),
                is_default: false,
            },
            LetterHeadInfo {
                name: "Grey".to_owned(),
                is_default: true,
            },
        ];
        assert_eq!(default_letterhead(&heads, "Plain"), "Plain");
        assert_eq!(default_letterhead(&heads, "Gone"), "Grey");
        assert_eq!(default_letterhead(&[], ""), NO_LETTERHEAD);
        let mut state = PrintPreviewState::new("Sales Invoice", "SI-1");
        state.active_letterhead = NO_LETTERHEAD.to_owned();
        assert_eq!(state.letterhead(), None);
        state.set_page(Vec::new());
        assert_eq!(state.preview_blocks[0].text, "Sales Invoice / Print");
    }
}
