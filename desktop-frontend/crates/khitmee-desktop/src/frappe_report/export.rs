use khitmee_erp::report::{export_report_csv, export_report_tsv, ReportResult};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Supported native disk export formats for Frappe reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// RFC 4180 UTF-8 CSV with BOM (Excel-friendly).
    Csv,
    /// Excel-compatible UTF-8 BOM Tab-Separated Values (`.tsv`).
    ExcelTsv,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::ExcelTsv => "tsv",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::ExcelTsv => "Excel TSV",
        }
    }
}

/// Summary of a completed disk export operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOutcome {
    pub path: PathBuf,
    pub rows_written: usize,
    pub format: ExportFormat,
}

/// Resolves the default directory for exported report files on Windows/Unix.
pub fn default_export_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let downloads = PathBuf::from(&profile).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
        let docs = PathBuf::from(&profile).join("Documents");
        if docs.is_dir() {
            return docs;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let downloads = PathBuf::from(&home).join("Downloads");
        if downloads.is_dir() {
            return downloads;
        }
    }
    std::env::temp_dir()
}

/// Produces a filesystem-safe filename for a report export.
pub fn build_export_filename(report_name: &str, format: ExportFormat) -> String {
    let sanitized: String = report_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem: String = sanitized
        .split('_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    let stem = if stem.is_empty() {
        "report".to_owned()
    } else {
        stem
    };
    let epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{stem}_{epoch_secs}.{}", format.extension())
}

/// Exports `report` into `target_dir` using an auto-generated filename and returns the written path.
pub fn export_report_to_dir(
    report: &ReportResult,
    target_dir: &Path,
    format: ExportFormat,
) -> Result<ExportOutcome, Box<dyn Error + Send + Sync>> {
    let filename = build_export_filename(&report.report_name, format);
    let path = target_dir.join(filename);
    export_report_to_path(report, &path, format)
}

/// Exports `report` to an explicit destination file `path`.
pub fn export_report_to_path(
    report: &ReportResult,
    path: &Path,
    format: ExportFormat,
) -> Result<ExportOutcome, Box<dyn Error + Send + Sync>> {
    let rows_written = match format {
        ExportFormat::Csv => export_report_csv(report, path)?,
        ExportFormat::ExcelTsv => export_report_tsv(report, path)?,
    };
    Ok(ExportOutcome {
        path: path.to_path_buf(),
        rows_written,
        format,
    })
}

pub(crate) struct QueryExcelExport {
    args: serde_json::Value,
    filename: String,
}

impl QueryExcelExport {
    pub(crate) fn execute(self, client: &khitmee_erp::ErpClient, directory: &Path) -> Result<PathBuf, String> {
        let _ = client.post_method("frappe.core.doctype.access_log.access_log.make_access_log", &serde_json::json!({
            "doctype": "", "report_name": self.args["report_name"], "filters": self.args["filters"],
            "file_type": "Excel", "method": "Export",
        }));
        let bytes = client.download_query_report_excel(&self.args).map_err(|error| error.to_string())?;
        let path = directory.join(self.filename).with_extension("xlsx");
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
        Ok(path)
    }
}

impl super::ReportController {
    pub(crate) fn excel_uses_local_rows(&self) -> bool {
        self.state().synchronous_prepared_result
            || matches!(self.state().mode, super::ReportMode::ReportBuilder(_))
    }

    pub(crate) fn query_excel_export(&self) -> Option<QueryExcelExport> {
        let result = self.state().result.as_ref()?;
        if self.excel_uses_local_rows() { return None; }
        let mut index: Vec<_> = result.rows.iter().filter(|row| !row.is_total_row).map(|row| row.source_index).collect();
        if index.is_empty() { return None; }
        let identity = index.iter().copied().eq(0..index.len());
        if identity { index.clear(); }
        let mut filters = self.state().result_filters.clone();
        filters.as_object_mut()?.retain(|_, value| value.as_i64() != Some(0));
        let applied_filters: serde_json::Map<_, _> = self.state().filters.iter().filter_map(|filter| {
            let value = filters.get(&filter.def.fieldname)?;
            Some((filter.def.label.clone(), if filter.def.fieldtype == "Check" { "Yes".into() } else { value.clone() }))
        }).collect();
        Some(QueryExcelExport {
            args: serde_json::json!({
                "cmd": "frappe.desk.query_report.export_query", "report_name": result.report_name,
                "custom_columns": [], "file_format_type": "Excel", "filters": filters, "applied_filters": applied_filters,
                "visible_idx": index, "ignore_visible_idx": identity, "csv_delimiter": ",", "csv_quoting": 2,
                "csv_decimal_sep": ".", "include_indentation": 0, "include_filters": 0,
                "export_in_background": 0, "include_hidden_columns": 0,
            }),
            filename: build_export_filename(&result.report_name, ExportFormat::ExcelTsv),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use khitmee_erp::report::{ReportColumn, ReportRow};
    use serde_json::json;

    #[test]
    fn sanitizes_export_filenames() {
        let name = build_export_filename("Profit & Loss / FY 2026: Q1", ExportFormat::Csv);
        assert!(name.starts_with("Profit_Loss_FY_2026_Q1_"));
        assert!(name.ends_with(".csv"));

        let fallback = build_export_filename("///", ExportFormat::ExcelTsv);
        assert!(fallback.starts_with("report_"));
        assert!(fallback.ends_with(".tsv"));
    }

    #[test]
    fn exports_report_to_directory_csv_and_tsv() {
        let report = ReportResult {
            report_name: "Stock Balance".to_owned(),
            columns: vec![
                ReportColumn {
                    fieldname: "item_code".to_owned(),
                    label: "Item Code".to_owned(),
                    fieldtype: "Link".to_owned(),
                    options: "Item".to_owned(),
                    width: 140.0,
                    hidden: false,
                },
                ReportColumn {
                    fieldname: "bal_qty".to_owned(),
                    label: "Balance Qty".to_owned(),
                    fieldtype: "Float".to_owned(),
                    options: String::new(),
                    width: 100.0,
                    hidden: false,
                },
            ],
            rows: vec![ReportRow {
                source_index: 0,
                values: vec![json!("ITEM-001"), json!(42.5)],
                indent: 0,
                is_total_row: false,
                bold: false,
            }],
            report_summary: Vec::new(),
            chart: None,
            skip_total_row: false,
            add_total_row: false,
            execution_time: None,
            message: None,
        };

        let dir = std::env::temp_dir().join("khitmee_desktop_report_export_test");
        let csv = export_report_to_dir(&report, &dir, ExportFormat::Csv).expect("csv export");
        assert_eq!(csv.rows_written, 1);
        assert!(csv.path.exists());

        let tsv = export_report_to_dir(&report, &dir, ExportFormat::ExcelTsv).expect("tsv export");
        assert_eq!(tsv.rows_written, 1);
        assert!(tsv.path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
