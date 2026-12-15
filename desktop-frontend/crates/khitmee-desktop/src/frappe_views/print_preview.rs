//! Print view (`/app/print/<doctype>/<name>`), see `ORACLE.md` section 4.

use super::pdf_raster::{render_page, DEFAULT_ZOOM, MAX_ZOOM, MIN_ZOOM};
use crate::frappe_views::tidy_error;
use crate::frappe_views::windows_print::{
    default_export_dir, default_pdf_filename, open_pdf_windows, print_pdf_windows,
    save_pdf_to_path, PrintDispatchOutcome,
};
use khitmee_erp::views::{retry_when_busy, LetterHeadInfo, PrintFormatInfo};
use khitmee_erp::write_path::LinkSearchOption;
use khitmee_erp::ErpClient;
use serde_json::{json, Value};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const STANDARD: &str = "Standard";
pub const NO_LETTERHEAD: &str = "No Letterhead";

#[derive(Clone, Debug, Default)]
pub struct PrintPreviewState {
    pub doctype: String,
    pub document_name: String,
    pub print_formats: Vec<PrintFormatInfo>,
    /// Empty until a format is chosen: the DocType's default then applies.
    pub active_print_format: String,
    pub letterheads: Vec<LetterHeadInfo>,
    pub active_letterhead: String,
    /// Page breadcrumb, e.g. `Sales Invoice / Khit Customer 0006 / Print`.
    pub breadcrumb: String,
    pub language: String,
    pub user_language: String,
    document_language: String,
    pub languages: Vec<LinkSearchOption>,
    pdf: Option<Arc<Vec<u8>>>,
    pub page: Option<SharedPixelBuffer<Rgba8Pixel>>,
    pub page_index: usize,
    pub page_count: usize,
    pub zoom: u16,
    initialized: bool,
    pub last_saved_pdf: Option<PathBuf>,
    pub status_message: String,
    pub status_is_error: bool,
    pub paper_size: String,
    pub orientation: String,
    pub show_item_options: bool,
    pub compact_items: Option<bool>,
    pub uom_after_quantity: Option<bool>,
    pub show_zero_taxes: Option<bool>,
    boot_print_settings: Option<Value>,
    #[cfg(windows)]
    default_paper_size: Option<String>,
    pub print_font: String,
    pub loading: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn setting_enabled(settings: &Value, key: &str) -> bool {
    let value = &settings[key];
    value.as_bool() == Some(true)
        || value.as_i64() == Some(1)
        || value.as_str() == Some("1")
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
            zoom: DEFAULT_ZOOM,
            breadcrumb: if document_name.is_empty() {
                format!("{doctype} / Print")
            } else {
                format!("{doctype} / {document_name} / Print")
            },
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
            .map_err(|err| self.fail(format!("Could not open {}: {err}", self.document_name)))?;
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
        self.active_letterhead = default_letterhead(&letterheads, text(&document, "letter_head"));
        letterheads.push(LetterHeadInfo {
            name: NO_LETTERHEAD.to_owned(),
            is_default: false,
        });
        self.letterheads = letterheads;

        self.document_language = text(&document, "language").to_owned();
        self.languages = retry_when_busy(|| client.list_print_languages())
            .unwrap_or_default();
        self.set_default_language();
        self.show_item_options = document["items"].is_array();
        if self.show_item_options {
            self.load_item_options(client);
        }
        self.initialized = true;
        self.refresh_preview(client)
    }

    fn load_item_options(&mut self, client: &ErpClient) {
        let settings = retry_when_busy(|| {
            client.get_method("frappe.client.get", &[("doctype", "Print Settings")])
        }).ok();
        self.apply_site_print_settings(settings.as_ref());
    }

    pub(crate) fn set_boot_print_settings(&mut self, boot: &Value) {
        self.boot_print_settings = boot["docs"].as_array()
            .and_then(|docs| docs.iter().find(|doc| doc["doctype"] == ":Print Settings"))
            .cloned();
    }

    pub(crate) fn take_boot_print_settings(&mut self) -> Option<Value> {
        self.boot_print_settings.take()
    }

    pub(crate) fn restore_boot_print_settings(&mut self, settings: Option<Value>) {
        self.boot_print_settings = settings;
    }

    fn apply_site_print_settings(&mut self, settings: Option<&Value>) {
        let Some(settings) = settings.or(self.boot_print_settings.as_ref()) else { return };
        self.compact_items = Some(setting_enabled(settings, "compact_item_print"));
        self.uom_after_quantity = Some(setting_enabled(settings, "print_uom_after_quantity"));
        self.show_zero_taxes = Some(setting_enabled(settings, "print_taxes_with_zero_amount"));
        #[cfg(windows)]
        {
            self.default_paper_size = settings["pdf_page_size"].as_str().map(str::to_owned);
        }
    }

    fn set_default_language(&mut self) {
        let format_language = self
            .format_info()
            .and_then(|format| format.default_print_language.as_deref())
            .unwrap_or_default();
        let language = [
            self.document_language.as_str(),
            format_language,
            self.user_language.as_str(),
        ]
        .into_iter()
        .find(|language| !language.is_empty())
        .unwrap_or("en")
        .to_owned();
        self.language = language;
        if !self
            .languages
            .iter()
            .any(|language| language.value == self.language)
        {
            self.languages.push(LinkSearchOption {
                value: self.language.clone(),
                description: if self.language == "en" { "English".into() } else { String::new() },
            });
        }
    }

    pub fn select_format(&mut self, format: String, client: &ErpClient) -> Result<(), String> {
        self.active_print_format = format;
        self.set_default_language();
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
            .filter(|name| !name.is_empty() && *name != NO_LETTERHEAD)
    }

    fn print_settings(&self, format: &str) -> Value {
        let mut settings = serde_json::Map::new();
        if !self.paper_size.is_empty() {
            settings.insert("pdf_page_size".into(), self.paper_size.as_str().into());
        }
        if format == STANDARD && !self.print_font.is_empty() {
            settings.insert("print_font".into(), self.print_font.as_str().into());
        }
        if !self.orientation.is_empty() {
            settings.insert("orientation".into(), self.orientation.as_str().into());
        }
        for (key, enabled) in [
            ("compact_item_print", self.compact_items),
            ("print_uom_after_quantity", self.uom_after_quantity),
            ("print_taxes_with_zero_amount", self.show_zero_taxes),
        ] {
            if let Some(enabled) = enabled {
                settings.insert(key.into(), json!(u8::from(enabled)));
            }
        }
        Value::Object(settings)
    }

    fn fetch_pdf(&self, client: &ErpClient) -> Result<Arc<Vec<u8>>, String> {
        let format = if self.active_print_format.is_empty() {
            STANDARD
        } else {
            &self.active_print_format
        };
        let settings = self.print_settings(format);
        let has_settings = settings.as_object().is_some_and(|settings| !settings.is_empty());
        #[cfg(windows)]
        let html_error = {
            // Desk renders HTML directly. Start with the same representation so
            // an unavailable server-side PDF generator cannot block the preview.
            match self.render_html_pdf(client, format, &settings) {
                Ok(pdf) => return Ok(Arc::new(pdf)),
                Err(error) => error,
            }
        };
        let result = retry_when_busy(|| {
            if self.uses_generator() {
                client.download_builder_pdf(
                    &self.doctype,
                    &self.document_name,
                    format,
                    &self.language,
                    self.letterhead().unwrap_or(NO_LETTERHEAD),
                )
            } else {
                client.download_print_pdf(
                    &self.doctype,
                    &self.document_name,
                    Some(format),
                    self.letterhead().is_none(),
                    self.letterhead(),
                    &self.language,
                    has_settings.then_some(&settings),
                )
            }
        });
        let pdf = match result {
            Ok(pdf) if pdf.starts_with(b"%PDF-") => pdf,
            result => {
                let reason = result.err().map(|err| err.to_string())
                    .unwrap_or_else(|| "ERPNext did not return a PDF".into());
                #[cfg(windows)]
                let reason = format!("HTML preview: {html_error}. ERP PDF: {reason}");
                return Err(reason);
            }
        };
        if !pdf.starts_with(b"%PDF-") {
            return Err("ERPNext did not return a PDF".to_owned());
        }
        Ok(Arc::new(pdf))
    }

    #[cfg(windows)]
    fn render_html_pdf(&self, client: &ErpClient, format: &str, settings: &Value) -> Result<Vec<u8>, String> {
        let preview = retry_when_busy(|| client.get_print_html_and_style(
            &self.doctype,
            &self.document_name,
            Some(format),
            self.letterhead().is_none(),
            self.letterhead(),
            &self.language,
            settings,
        )).map_err(|err| err.to_string())?;
        if preview.html.trim().is_empty() {
            return Err("ERPNext returned an empty print format".into());
        }
        // "Default" means the site's Print Settings page size, not Edge's locale default.
        let default_paper = self.default_paper_size.clone().unwrap_or_else(|| {
            client
                .get_method(
                    "frappe.client.get_single_value",
                    &[("doctype", "Print Settings"), ("field", "pdf_page_size")],
                )
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        });
        let pdf = super::print_html::to_pdf(
            client.base_url(),
            &preview,
            &self.paper_size,
            &self.orientation,
            &default_paper,
            |path| client.get_bytes(path).ok(),
        )?;
        if pdf.starts_with(b"%PDF-") {
            Ok(pdf)
        } else {
            Err("Microsoft Edge returned an invalid PDF".into())
        }
    }

    pub fn discard_pdf(&mut self) {
        self.pdf = None;
        self.page = None;
        self.page_index = 0;
        self.page_count = 0;
    }

    pub fn has_pdf(&self) -> bool {
        self.pdf.is_some()
    }

    pub fn refresh_preview(&mut self, client: &ErpClient) -> Result<(), String> {
        if !self.initialized {
            return self.load_from_erp(client);
        }
        self.discard_pdf();
        self.pdf = Some(
            self.fetch_pdf(client)
                .map_err(|err| self.fail(format!("Print preview failed: {err}")))?,
        );
        self.show_page(0, self.zoom)
    }

    /// Called on an ERP worker for both initial display and page/zoom changes.
    pub fn show_page(&mut self, index: usize, zoom: u16) -> Result<(), String> {
        let Some(pdf) = self.pdf.clone() else {
            return Ok(());
        };
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let (count, pixels) = render_page(pdf, index, zoom).map_err(|err| self.fail(err))?;
        self.page = Some(SharedPixelBuffer::clone_from_slice(
            pixels.data_as_u8_slice(),
            u32::from(pixels.width()),
            u32::from(pixels.height()),
        ));
        self.page_count = count;
        self.page_index = index;
        self.zoom = zoom;
        self.loading = false;
        self.status_is_error = false;
        self.status_message.clear();
        Ok(())
    }

    pub fn save_pdf_to(
        &mut self,
        client: &ErpClient,
        target_path: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let pdf = match &self.pdf {
            Some(pdf) => Arc::clone(pdf),
            None => self.fetch_pdf(client).map_err(|err| self.fail(err))?,
        };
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
        let outcome = if let Some(printer) = printer_name {
            print_pdf_windows(&pdf, Some(printer)).map_err(|err| self.fail(err))?
        } else {
            open_pdf_windows(&pdf).map_err(|err| self.fail(err))?;
            PrintDispatchOutcome {
                summary: format!("Opened {} for printing", pdf.display()),
                pdf_path: pdf,
                printer_name: None,
            }
        };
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
    fn item_print_options_override_site_defaults_with_zero() {
        let mut state = PrintPreviewState::new("Sales Invoice", "SI-1");
        assert_eq!(state.print_settings(STANDARD), json!({}));
        state.set_boot_print_settings(&json!({
            "docs": [
                { "doctype": "System Settings", "compact_item_print": 0 },
                {
                    "doctype": ":Print Settings",
                    "name": "Print Settings",
                    "compact_item_print": 1,
                    "print_uom_after_quantity": true,
                    "print_taxes_with_zero_amount": "1",
                },
            ],
        }));
        state.apply_site_print_settings(None);
        assert_eq!(state.print_settings(STANDARD), json!({
            "compact_item_print": 1,
            "print_uom_after_quantity": 1,
            "print_taxes_with_zero_amount": 1,
        }));
        state.compact_items = Some(false);
        state.uom_after_quantity = Some(false);
        state.show_zero_taxes = Some(false);
        assert_eq!(state.print_settings(STANDARD), json!({
            "compact_item_print": 0,
            "print_uom_after_quantity": 0,
            "print_taxes_with_zero_amount": 0,
        }));
    }

    #[test]
    fn open_print_preview_preserves_boot_print_settings_for_item_option_defaults() {
        let mut controller = crate::frappe_views::FrappeViewsController::new(
            "Sales Invoice",
            chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
        );
        controller.print_preview.set_boot_print_settings(&json!({
            "docs": [{
                "doctype": ":Print Settings",
                "name": "Print Settings",
                "compact_item_print": 1,
                "print_uom_after_quantity": 1,
                "print_taxes_with_zero_amount": 0,
            }]
        }));
        controller
            .open_print_preview("Sales Invoice", "SI-1", None)
            .expect("open print preview");
        controller.print_preview.apply_site_print_settings(None);
        assert_eq!(controller.print_preview.compact_items, Some(true));
        assert_eq!(controller.print_preview.uom_after_quantity, Some(true));
        assert_eq!(controller.print_preview.show_zero_taxes, Some(false));
        controller.print_preview.compact_items = Some(false);
        assert_eq!(
            controller.print_preview.print_settings(STANDARD),
            json!({
                "compact_item_print": 0,
                "print_uom_after_quantity": 1,
                "print_taxes_with_zero_amount": 0,
            })
        );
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
    }
}
