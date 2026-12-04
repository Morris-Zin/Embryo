//! Windows fallback for sites that can render a print format as HTML but cannot export it as PDF.

#[cfg(windows)]
pub(super) fn to_pdf(
    base_url: &str,
    preview: &khitmee_erp::views::PrintHtmlAndStyle,
    paper_size: &str,
    orientation: &str,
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
    let paper = match paper_size {
        "A3" | "A5" | "Letter" | "Legal" | "Tabloid" => paper_size,
        _ => "A4",
    };
    let layout = if orientation == "Landscape" { "landscape" } else { "portrait" };
    let page = format!(
        r#"<!DOCTYPE html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data: {origin}; font-src data: {origin}; base-uri {origin}">
<base href="{origin}/"><style>{}
@page {{ size: {paper} {layout}; margin: 12mm; }}
html,body {{ margin: 0; background: white; }}
.print-format {{ padding: 0 !important; margin: 0 !important; max-width: none !important; }}
</style>{}"#,
        preview.style, preview.html,
    );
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
