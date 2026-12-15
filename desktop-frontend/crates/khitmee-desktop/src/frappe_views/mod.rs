pub mod calendar;
pub mod dashboard;
pub mod kanban;
mod pdf_raster;
mod print_html;
pub mod print_preview;
pub mod windows_print;

use chrono::NaiveDate;
use khitmee_erp::ErpClient;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub use calendar::{
    CalendarCellViewModel, CalendarEventPillViewModel, CalendarMode, CalendarViewState,
};
pub use dashboard::{
    ChartCardViewModel, ChartPointViewModel, DashboardViewState, NumberCardViewModel,
};
pub use kanban::{KanbanCardViewModel, KanbanColumnViewModel, KanbanViewState};
pub use print_preview::PrintPreviewState;
pub use windows_print::{
    build_windows_print_command, default_export_dir, default_pdf_filename, list_windows_printers,
    open_pdf_windows, print_pdf_windows, save_pdf_to_path, PrintCommandRunner,
    PrintDispatchOutcome,
};

/// Drops transport noise from an ERP error so the sentence the web's message
/// dialog shows remains.
pub fn tidy_error(message: &str) -> String {
    if let Some(start) = message.find("HTTP ") {
        let rest = &message[start..];
        if let Some(at) = rest.find("frappe.exceptions.") {
            if let Some((_, sentence)) = rest[at..].split_once(": ") {
                return format!("{}{sentence}", &message[..start]);
            }
        }
    }
    // Raw downloads quote the response body (HTML or a traceback).
    if let Some(start) = message.find("ERP request ") {
        if let Some((_, status)) = message[start..].split_once("failed with ") {
            let status = status.split(':').next().unwrap_or(status);
            return format!("{}the server answered {status}", &message[..start]);
        }
    }
    message.to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrappeViewMode {
    List,
    Report,
    Dashboard,
    Kanban,
    Calendar,
    PrintPreview,
}

impl FrappeViewMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            FrappeViewMode::List => "list",
            FrappeViewMode::Report => "report",
            FrappeViewMode::Dashboard => "dashboard",
            FrappeViewMode::Kanban => "kanban",
            FrappeViewMode::Calendar => "calendar",
            FrappeViewMode::PrintPreview => "print",
        }
    }

    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "report" => FrappeViewMode::Report,
            "dashboard" => FrappeViewMode::Dashboard,
            "kanban" => FrappeViewMode::Kanban,
            "calendar" => FrappeViewMode::Calendar,
            "print" | "print-preview" | "print_preview" => FrappeViewMode::PrintPreview,
            _ => FrappeViewMode::List,
        }
    }

    /// Maps to `AppWindow.current-screen` IDs published by `shard-0-scaffold`.
    pub fn screen_id(&self) -> i32 {
        match self {
            FrappeViewMode::List => 5,
            FrappeViewMode::Report => 10,
            FrappeViewMode::Dashboard => 11,
            FrappeViewMode::Kanban => 12,
            FrappeViewMode::Calendar => 13,
            FrappeViewMode::PrintPreview => 14,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrappeViewsController {
    pub startup_warning_checked: bool,
    pub error_dialog: String,
    pub active_doctype: String,
    pub active_view: FrappeViewMode,
    pub dashboard: DashboardViewState,
    pub kanban: KanbanViewState,
    pub calendar: CalendarViewState,
    pub print_preview: PrintPreviewState,
}

impl FrappeViewsController {
    pub fn new(doctype: &str, today: NaiveDate) -> Self {
        Self {
            active_doctype: doctype.to_owned(),
            active_view: FrappeViewMode::List,
            // Until the first load answers, "empty" would be a false statement.
            dashboard: DashboardViewState {
                doctype: doctype.to_owned(),
                loading: true,
                ..DashboardViewState::default()
            },
            kanban: KanbanViewState {
                doctype: doctype.to_owned(),
                loading: true,
                ..KanbanViewState::default()
            },
            startup_warning_checked: false,
            error_dialog: String::new(),
            calendar: CalendarViewState::new(doctype, today),
            print_preview: PrintPreviewState::new(doctype, ""),
        }
    }

    pub fn switch_view(
        &mut self,
        view: FrappeViewMode,
        doctype: &str,
        client: Option<&ErpClient>,
    ) -> Result<i32, String> {
        self.active_doctype = doctype.to_owned();
        self.active_view = view;
        if let Some(client) = client {
            match view {
                FrappeViewMode::Dashboard => {
                    // Callers ignore the error, so it must also reach the view.
                    let choices = if self.dashboard.doctype == doctype {
                        self.dashboard.chart_choices.clone()
                    } else {
                        Default::default()
                    };
                    match DashboardViewState::load_from_erp(client, doctype, choices) {
                        Ok(dashboard) => self.dashboard = dashboard,
                        Err(message) => {
                            self.dashboard = DashboardViewState::failed(doctype, &message);
                            return Err(message);
                        }
                    }
                }
                FrappeViewMode::Kanban => {
                    // A route may preselect a board; the loader ignores unknown names.
                    let preferred = Some(self.kanban.active_board_name.as_str())
                        .filter(|name| !name.is_empty());
                    let filters = if self.kanban.doctype == doctype {
                        self.kanban.standard_filters.clone()
                    } else {
                        Default::default()
                    };
                    match KanbanViewState::load_from_erp(client, doctype, preferred, filters) {
                        Ok(kanban) => self.kanban = kanban,
                        Err(message) => {
                            self.kanban = KanbanViewState::failed(doctype, &message);
                            return Err(message);
                        }
                    }
                }
                FrappeViewMode::Calendar => {
                    if self.calendar.doctype != doctype {
                        let mut calendar = CalendarViewState::new(doctype, self.calendar.today);
                        calendar.system_zone = self.calendar.system_zone;
                        self.calendar = calendar;
                    }
                    self.calendar.load_from_erp(client)?;
                }
                FrappeViewMode::List | FrappeViewMode::Report | FrappeViewMode::PrintPreview => {}
            }
        }
        Ok(view.screen_id())
    }

    pub fn open_named_dashboard(
        &mut self,
        dashboard_name: &str,
        client: Option<&ErpClient>,
    ) -> Result<i32, String> {
        self.active_view = FrappeViewMode::Dashboard;
        let choices = if self.dashboard.named_dashboard && self.dashboard.dashboard_name == dashboard_name {
            self.dashboard.chart_choices.clone()
        } else {
            Default::default()
        };
        if let Some(client) = client {
            match DashboardViewState::load_named_from_erp(client, dashboard_name, choices) {
                Ok(dashboard) => self.dashboard = dashboard,
                Err(message) => {
                    self.dashboard = DashboardViewState::failed_named(dashboard_name, &message);
                    return Err(message);
                }
            }
        } else {
            self.dashboard = DashboardViewState {
                dashboard_name: dashboard_name.to_owned(),
                named_dashboard: true,
                chart_choices: choices,
                ..DashboardViewState::default()
            };
        }
        Ok(FrappeViewMode::Dashboard.screen_id())
    }

    pub fn open_print_preview(
        &mut self,
        doctype: &str,
        document_name: &str,
        client: Option<&ErpClient>,
    ) -> Result<i32, String> {
        self.active_doctype = doctype.to_owned();
        self.active_view = FrappeViewMode::PrintPreview;
        let requested = std::mem::take(&mut self.print_preview.active_print_format);
        let user_language = std::mem::take(&mut self.print_preview.user_language);
        let boot_print_settings = self.print_preview.take_boot_print_settings();
        self.print_preview = PrintPreviewState::new(doctype, document_name);
        self.print_preview.active_print_format = requested;
        self.print_preview.user_language = user_language;
        self.print_preview.restore_boot_print_settings(boot_print_settings);
        if let Some(client) = client {
            self.print_preview.load_from_erp(client)?;
        }
        Ok(FrappeViewMode::PrintPreview.screen_id())
    }

    pub fn move_kanban_card(
        &mut self,
        client: Option<&ErpClient>,
        card_name: &str,
        from_column: &str,
        to_column: &str,
        slot: usize,
    ) -> Result<(), String> {
        // The view asks for a column's next page through the same callback.
        if card_name == kanban::LOAD_MORE_CARD && from_column == to_column {
            return self.kanban.load_more(from_column);
        }
        match client {
            Some(client) => {
                self.kanban
                    .move_card_and_sync(client, card_name, from_column, to_column, slot)
            }
            None => self
                .kanban
                .move_card_local(card_name, from_column, to_column, slot)
                .map(|_| ()),
        }
    }

    pub fn save_current_print_pdf(
        &mut self,
        client: &ErpClient,
        target_path: Option<&Path>,
    ) -> Result<PathBuf, String> {
        self.print_preview.save_pdf_to(client, target_path)
    }

    pub fn print_current_document(
        &mut self,
        client: &ErpClient,
        printer_name: Option<&str>,
    ) -> Result<PrintDispatchOutcome, String> {
        self.print_preview
            .print_to_windows_printer(client, printer_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidies_transport_noise_out_of_errors() {
        assert_eq!(
            tidy_error("HTTP 417 Expectation Failed: frappe.exceptions.ValidationError: start is not a valid field of Sales Invoice"),
            "start is not a valid field of Sales Invoice"
        );
        assert_eq!(
            tidy_error("PDF download failed: ERP request api/x?y=1 failed with HTTP 502 Bad Gateway: <html>"),
            "PDF download failed: the server answered HTTP 502 Bad Gateway"
        );
        assert_eq!(tidy_error("Not signed in."), "Not signed in.");
    }

    #[test]
    fn maps_view_modes_to_scaffold_screen_ids() {
        assert_eq!(FrappeViewMode::from_str("list").screen_id(), 5);
        assert_eq!(FrappeViewMode::from_str("report").screen_id(), 10);
        assert_eq!(FrappeViewMode::from_str("dashboard").screen_id(), 11);
        assert_eq!(FrappeViewMode::from_str("kanban").screen_id(), 12);
        assert_eq!(FrappeViewMode::from_str("calendar").screen_id(), 13);
        assert_eq!(FrappeViewMode::from_str("print").screen_id(), 14);
    }

    #[test]
    fn controller_switches_views_and_opens_print_preview_offline() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut controller = FrappeViewsController::new("Sales Invoice", today);
        let screen = controller
            .switch_view(FrappeViewMode::Calendar, "Sales Invoice", None)
            .expect("switch to calendar");
        assert_eq!(screen, 13);
        assert_eq!(controller.calendar.cells.len(), 42);

        let print_screen = controller
            .open_print_preview("Sales Invoice", "ACC-SINV-001", None)
            .expect("open print preview");
        assert_eq!(print_screen, 14);
        assert_eq!(controller.print_preview.document_name, "ACC-SINV-001");
    }
}
