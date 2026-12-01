use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintDispatchOutcome {
    pub pdf_path: PathBuf,
    pub printer_name: Option<String>,
    pub summary: String,
}

pub trait PrintCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
}

#[derive(Default)]
pub struct SystemPrintCommandRunner;

impl PrintCommandRunner for SystemPrintCommandRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|err| format!("Failed to launch {program}: {err}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!(
                "{program} exited with {}: {}",
                output.status,
                if detail.is_empty() {
                    "unknown print error"
                } else {
                    &detail
                }
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
}

pub fn sanitize_filename_part(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let safe = match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        out.push(safe);
    }
    let trimmed = out.trim().trim_matches('.');
    if trimmed.is_empty() {
        "document".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn default_pdf_filename(doctype: &str, name: &str) -> String {
    format!(
        "{}-{}.pdf",
        sanitize_filename_part(doctype),
        sanitize_filename_part(name)
    )
}

pub fn default_export_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        if !profile.trim().is_empty() {
            return PathBuf::from(profile)
                .join("Documents")
                .join("Khitmee-ERP")
                .join("Prints");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join("Khitmee-ERP").join("Prints");
        }
    }
    std::env::temp_dir().join("khitmee-erp-prints")
}

pub fn save_pdf_to_path(pdf_bytes: &[u8], output_path: &Path) -> Result<PathBuf, String> {
    if pdf_bytes.is_empty() {
        return Err("Cannot save empty PDF payload.".to_owned());
    }
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "Failed to create export directory {}: {err}",
                    parent.display()
                )
            })?;
        }
    }
    fs::write(output_path, pdf_bytes)
        .map_err(|err| format!("Failed to write PDF to {}: {err}", output_path.display()))?;
    Ok(output_path.to_path_buf())
}

pub fn escape_powershell_single_quoted(value: &str) -> String {
    value.replace('\'', "''")
}

pub fn build_windows_print_command(pdf_path: &Path, printer_name: Option<&str>) -> (String, Vec<String>) {
    let path_str = escape_powershell_single_quoted(&pdf_path.to_string_lossy());
    let script = match printer_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(printer) => {
            let escaped_printer = escape_powershell_single_quoted(printer);
            format!(
                "Start-Process -FilePath '{path_str}' -Verb PrintTo -ArgumentList '\"{escaped_printer}\"' -WindowStyle Hidden"
            )
        }
        None => format!(
            "Start-Process -FilePath '{path_str}' -Verb Print -WindowStyle Hidden"
        ),
    };
    (
        "powershell.exe".to_owned(),
        vec![
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            script,
        ],
    )
}

pub fn print_pdf_with_runner<R: PrintCommandRunner>(
    runner: &R,
    pdf_path: &Path,
    printer_name: Option<&str>,
) -> Result<PrintDispatchOutcome, String> {
    if !pdf_path.exists() {
        return Err(format!(
            "PDF file does not exist for printing: {}",
            pdf_path.display()
        ));
    }
    let (program, args) = build_windows_print_command(pdf_path, printer_name);
    runner.run(&program, &args)?;
    let target = printer_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let summary = match &target {
        Some(printer) => format!("Sent {} to printer '{printer}'", pdf_path.display()),
        None => format!("Sent {} to default Windows printer", pdf_path.display()),
    };
    Ok(PrintDispatchOutcome {
        pdf_path: pdf_path.to_path_buf(),
        printer_name: target,
        summary,
    })
}

pub fn print_pdf_windows(
    pdf_path: &Path,
    printer_name: Option<&str>,
) -> Result<PrintDispatchOutcome, String> {
    let runner = SystemPrintCommandRunner;
    print_pdf_with_runner(&runner, pdf_path, printer_name)
}

pub fn open_pdf_windows(pdf_path: &Path) -> Result<(), String> {
    if !pdf_path.exists() {
        return Err(format!("PDF file does not exist: {}", pdf_path.display()));
    }
    let escaped = escape_powershell_single_quoted(&pdf_path.to_string_lossy());
    let runner = SystemPrintCommandRunner;
    runner
        .run(
            "powershell.exe",
            &[
                "-NoProfile".to_owned(),
                "-NonInteractive".to_owned(),
                "-Command".to_owned(),
                format!("Start-Process -FilePath '{escaped}'"),
            ],
        )
        .map(|_| ())
}

pub fn list_windows_printers() -> Vec<String> {
    let runner = SystemPrintCommandRunner;
    let Ok(output) = runner.run(
        "powershell.exe",
        &[
            "-NoProfile".to_owned(),
            "-NonInteractive".to_owned(),
            "-Command".to_owned(),
            "Get-Printer | Select-Object -ExpandProperty Name".to_owned(),
        ],
    ) else {
        return Vec::new();
    };
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct RecordingRunner {
        calls: RefCell<Vec<(String, Vec<String>)>>,
    }

    impl PrintCommandRunner for RecordingRunner {
        fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
            self.calls
                .borrow_mut()
                .push((program.to_owned(), args.to_vec()));
            Ok(String::new())
        }
    }

    #[test]
    fn sanitizes_windows_illegal_filename_characters() {
        assert_eq!(
            default_pdf_filename("Sales Invoice", "ACC/SINV:2026*01?"),
            "Sales Invoice-ACC_SINV_2026_01_.pdf"
        );
    }

    #[test]
    fn builds_escaped_powershell_print_commands_and_dispatches_via_runner() {
        let temp_dir = std::env::temp_dir().join("khitmee-views-print-test");
        let pdf_path = temp_dir.join("O'Brien-Invoice.pdf");
        save_pdf_to_path(b"%PDF-1.4\n%%EOF\n", &pdf_path).expect("save pdf");

        let runner = RecordingRunner {
            calls: RefCell::new(Vec::new()),
        };
        let outcome =
            print_pdf_with_runner(&runner, &pdf_path, Some("Office HP's Laser")).expect("dispatch");
        assert!(outcome.summary.contains("Office HP's Laser"));

        let calls = runner.calls.borrow();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "powershell.exe");
        let cmd = calls[0].1.last().expect("command script");
        assert!(cmd.contains("O''Brien-Invoice.pdf"));
        assert!(cmd.contains("-Verb PrintTo"));
        assert!(cmd.contains("Office HP''s Laser"));

        let _ = fs::remove_file(&pdf_path);
        let _ = fs::remove_dir(&temp_dir);
    }
}
